use chatsvc::ConversationRef;
use chatsvc::ams::AmsImage;
use chatsvc::cross_posts::NewCrossPost;
use chatsvc::message_extensions::card_mark;
use chrono::{DateTime, Utc};
use graph::{FileReference, HostedImage, MessageExtras, OutgoingCard, OutgoingMention};
use serde_json::{Value, json};

use crate::actions::outgoing;
use crate::cross_post::CrossPostMark;
use crate::emoticon_tags::CUSTOM_ITEMTYPE;
use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::markdown::escape_html;
use crate::mentions::MentionInput;
use crate::remote::Remote;
use crate::reply_limit::{AUTHOR_AND_OWNERS, REPLY_PERMISSION};
use crate::teams_quote::{TeamsQuote, chatsvc_mention_html, message_properties};

const AMS_IMAGE_ITEMTYPE: &str = "http://schema.skype.com/AMSImage";
const FILE_ITEMTYPE: &str = "http://schema.skype.com/File";
const HOSTED_PREFIX: &str = "../hostedContents/";
const HOSTED_SUFFIX: &str = "/$value";
const SITE_SEGMENTS: [&str; 2] = ["/personal/", "/sites/"];

/// What was posted, in Graph form for the cache, and the html the cache keeps.
pub(crate) struct ChatsvcSent {
    pub message: graph::Message,
    pub html: String,
}

impl<R: Remote> SyncEngine<R> {
    pub(crate) async fn upload_images(
        &self,
        conversation_id: &str,
        images: &[HostedImage],
    ) -> Result<Vec<AmsImage>> {
        let mut uploaded = Vec::new();
        for image in images {
            uploaded.push(
                self.remote
                    .upload_ams_image(conversation_id, &image.bytes, &image_file_name(image))
                    .await?,
            );
        }
        Ok(uploaded)
    }

    /// Posts like Teams web: mention spans, AMS images and the `files` property; `quote` puts a reply quote first.
    pub(crate) async fn send_via_chatsvc(
        &self,
        conversation: &ConversationRef,
        root_id: Option<&str>,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
        quotes: &[TeamsQuote],
    ) -> Result<ChatsvcSent> {
        self.send_with_subject(
            conversation,
            root_id,
            html,
            None,
            mentions,
            extras,
            quotes,
            None,
        )
        .await
    }

    /// A post of a channel. Graph takes it, unless the author limits the replies or adds more
    /// channels: only Teams' own services know that. `banner` only counts in a post for several
    /// channels; elsewhere it is added to the finished post.
    pub(crate) async fn send_post(
        &self,
        (team_id, channel_id): (&str, &str),
        html: &str,
        subject: Option<&str>,
        mentions: &[MentionInput],
        extras: &MessageExtras,
        banner: Option<(&str, &str)>,
    ) -> Result<ChatsvcSent> {
        let conversation = Conversation::Channel {
            team_id: team_id.to_owned(),
        };
        if !extras.limit_replies && extras.cross_post_channels.is_empty() {
            let (html, mentions) = outgoing(&conversation, html, mentions)?;
            let message = self
                .remote
                .send_channel_message(team_id, channel_id, &html, subject, &mentions, extras)
                .await?;
            return Ok(ChatsvcSent { message, html });
        }
        let (html, mentions) = outgoing(&conversation, html, &self.with_chatsvc_ids(mentions)?)?;
        self.send_with_subject(
            &ConversationRef::channel_root(channel_id),
            None,
            &html,
            subject,
            &mentions,
            extras,
            &[],
            banner,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_with_subject(
        &self,
        conversation: &ConversationRef,
        root_id: Option<&str>,
        html: &str,
        subject: Option<&str>,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
        quotes: &[TeamsQuote],
        banner: Option<(&str, &str)>,
    ) -> Result<ChatsvcSent> {
        let mut properties = message_properties(
            quotes,
            mentions,
            extras.importance,
            &files_property(&extras.files),
        )
        .ok_or(Error::Unsupported(
            "a team or tag mention that only has its Graph id",
        ))?;
        if extras.share_in_main && root_id.is_some() {
            properties["isSharedInMain"] = json!(true);
        }
        if let Some(subject) = subject {
            properties["subject"] = json!(subject);
        }
        if extras.limit_replies && root_id.is_none() {
            properties[REPLY_PERMISSION] = json!(AUTHOR_AND_OWNERS);
        }
        self.ensure_display_name().await?;
        let me = self
            .me()
            .ok_or(Error::Unsupported("sending before sign-in"))?;
        let conversation_id = conversation.conversation_id();
        let uploaded = self.upload_images(&conversation_id, &extras.images).await?;
        let body = with_ams_images(html, &uploaded);
        let quote_html: String = quotes.iter().map(|quote| quote.html.as_str()).collect();
        let mut content = format!("{quote_html}{}", chatsvc_mention_html(&body, mentions));
        put_cards(&mut content, &mut properties, &extras.cards);
        let (message_id, cross_post) = if extras.cross_post_channels.is_empty() {
            let posted = self.remote.post_chatsvc_message(
                extras.client_message_id.as_deref(),
                conversation,
                &content,
                &me.display_name,
                &properties,
            );
            (posted.await?, None)
        } else {
            // It reaches the other channels as it is now, so nothing can follow in a second request.
            if let Some((title, cards)) = banner {
                properties["title"] = json!(title);
                properties["cards"] = json!(cards);
            }
            if let Some(links) = &extras.links_json {
                properties["links"] = json!(links);
            }
            let client_message_id =
                (extras.client_message_id.clone()).unwrap_or_else(chatsvc::new_client_message_id);
            let post = NewCrossPost {
                client_message_id: &client_message_id,
                channel_id: &conversation_id,
                other_channels: &extras.cross_post_channels,
                html: &content,
                author: &format!("8:orgid:{}", me.user_id),
                display_name: &me.display_name,
                properties: &properties,
            };
            let posted = self.remote.create_cross_post(&post).await?;
            (
                posted.message_id.clone(),
                Some(CrossPostMark::from(posted).attachment()),
            )
        };
        let created_at = message_id
            .parse::<i64>()
            .ok()
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or_else(Utc::now);
        let cached_html = format!("{quote_html}{body}{}", extras.cards_html());
        let attachments: Vec<Value> = extras
            .files
            .iter()
            .map(|file| {
                json!({
                    "id": file.attachment_id,
                    "contentType": "reference",
                    "contentUrl": file.content_url,
                    "name": file.name,
                })
            })
            .chain(extras.cards.iter().map(OutgoingCard::attachment))
            .chain(cross_post)
            .collect();
        let message = serde_json::from_value(json!({
            "id": message_id,
            "messageType": "message",
            "createdDateTime": created_at.to_rfc3339(),
            "replyToId": root_id,
            "sharedInMain": extras.share_in_main && root_id.is_some(),
            "importance": extras.importance,
            "subject": subject,
            "from": {"user": {"id": me.user_id, "displayName": me.display_name}},
            "body": {"contentType": "html", "content": cached_html},
            "mentions": mentions.iter().map(OutgoingMention::to_json).collect::<Vec<_>>(),
            "attachments": attachments,
        }))
        .map_err(|_| Error::Unsupported("a chatsvc send without a message shape"))?;
        Ok(ChatsvcSent {
            message,
            html: cached_html,
        })
    }
}

/// The cards stand after the text, and the property holds what is in them.
pub(crate) fn put_cards(html: &mut String, properties: &mut Value, cards: &[OutgoingCard]) {
    if cards.is_empty() {
        return;
    }
    for card in cards {
        html.push_str(&card_mark(&card.id));
    }
    properties["cards"] = json!(cards_property(cards));
}

/// The places of the cards a stored message has.
pub(crate) fn stored_card_marks(property: &Value) -> String {
    let cards: Vec<Value> = (property.as_str())
        .and_then(|cards| serde_json::from_str(cards).ok())
        .unwrap_or_default();
    (cards.iter())
        .filter_map(|card| card["cardClientId"].as_str())
        .map(card_mark)
        .collect()
}

/// The `cards` property, JSON in a string as Teams writes it.
fn cards_property(cards: &[OutgoingCard]) -> String {
    let entry = |card: &OutgoingCard| {
        json!({
            "cardClientId": card.id,
            "appId": card.app_id,
            "appName": card.app_name,
            "appIcon": card.app_icon,
            "contentType": card.content_type,
            "content": serde_json::from_str::<Value>(&card.content).unwrap_or_default(),
        })
    };
    Value::Array(cards.iter().map(entry).collect()).to_string()
}

pub fn image_file_name(image: &HostedImage) -> String {
    let extension = image
        .content_type
        .rsplit('/')
        .next()
        .filter(|extension| !extension.is_empty())
        .unwrap_or("png");
    format!("image.{extension}")
}

fn default_alt() -> String {
    "image".to_owned()
}

/// Escaped, for a new tag.
fn alt_of(tag: &str) -> String {
    scraper::Html::parse_fragment(tag)
        .root_element()
        .descendants()
        .filter_map(scraper::ElementRef::wrap)
        .find_map(|element| element.value().attr("alt"))
        .filter(|alt| !alt.trim().is_empty())
        .map_or_else(default_alt, escape_html)
}

/// Swaps each Graph `../hostedContents/{n}/$value` image for its AMS upload; images not placed in the text go last.
pub fn with_ams_images(html: &str, uploaded: &[AmsImage]) -> String {
    let mut body = html.to_owned();
    for (index, image) in uploaded.iter().enumerate() {
        let placeholder = format!("{HOSTED_PREFIX}{}{HOSTED_SUFFIX}", index + 1);
        let place = image_tag_around(&body, &placeholder);
        let alt = place.map_or_else(default_alt, |(start, end)| alt_of(&body[start..end]));
        let tag = format!(
            "<img itemtype=\"{AMS_IMAGE_ITEMTYPE}\" itemscope=\"\" src=\"{}\" itemid=\"{}\" alt=\"{alt}\">",
            image.url, image.object_id
        );
        match place {
            Some((start, end)) => body.replace_range(start..end, &tag),
            None => body.push_str(&format!("<p>{tag}</p>")),
        }
    }
    body
}

/// [`graph_picture_as_ams`] for each picture inside an edited text.
pub(crate) fn graph_pictures_as_ams(html: &str) -> String {
    let mut parts = html.split("<img ");
    let mut body = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (tag, after) = part.split_at(part.find('>').map_or(part.len(), |end| end + 1));
        let tag = format!("<img {tag}");
        if tag.contains("schema.skype.com/Emoji") || tag.contains(CUSTOM_ITEMTYPE) {
            body.push_str(&tag);
        } else {
            body.push_str(&graph_picture_as_ams(&tag));
        }
        body.push_str(after);
    }
    body
}

/// `media` with a picture Graph serves from a channel or chat message written as the Teams
/// image behind it. Teams' own chat service does not know the Graph link and drops it on an edit.
pub(crate) fn graph_picture_as_ams(media: &str) -> String {
    let Some(at) = media.find(" src=\"") else {
        return media.to_owned();
    };
    let start = at + " src=\"".len();
    let Some(length) = media[start..].find('"') else {
        return media.to_owned();
    };
    let source = media[start..start + length].replace("&amp;", "&");
    let Some(ams) = chatsvc::hosted_content_image_url(&source) else {
        return media.to_owned();
    };
    let Some(object_id) = ams
        .split("/objects/")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .filter(|id| !id.is_empty())
    else {
        return media.to_owned();
    };
    let url = match ams.find("/views/") {
        Some(views) => format!("{}/views/imgo", &ams[..views]),
        None => ams.clone(),
    };
    // A kept picture is a paragraph of its own; its tag is all of it, whatever its attributes hold.
    let whole = media
        .strip_prefix("<p>")
        .and_then(|inner| inner.strip_suffix("</p>"))
        .filter(|inner| inner.starts_with("<img"))
        .map(|inner| ("<p>".len(), "<p>".len() + inner.len()));
    let (Some(tag_start), Some(tag_end)) = whole.map_or_else(
        || {
            (
                media[..at].rfind("<img"),
                media[at..].find('>').map(|end| at + end + 1),
            )
        },
        |(start, end)| (Some(start), Some(end)),
    ) else {
        return media.to_owned();
    };
    // The picture keeps the size it was shown at.
    let original = scraper::Html::parse_fragment(&media[tag_start..tag_end]);
    let size: String = original
        .root_element()
        .descendants()
        .filter_map(scraper::ElementRef::wrap)
        .find(|element| element.value().name() == "img")
        .map(|image| {
            ["width", "height"]
                .iter()
                .filter_map(|name| {
                    let value = image.value().attr(name)?;
                    Some(format!(" {name}=\"{}\"", escape_html(value)))
                })
                .collect()
        })
        .unwrap_or_default();
    let tag = format!(
        "<img itemtype=\"{AMS_IMAGE_ITEMTYPE}\" itemscope=\"\" src=\"{}\" itemid=\"{}\" alt=\"{}\"{size}>",
        escape_html(&url),
        escape_html(object_id),
        alt_of(&media[tag_start..tag_end])
    );
    format!("{}{tag}{}", &media[..tag_start], &media[tag_end..])
}

fn image_tag_around(html: &str, source: &str) -> Option<(usize, usize)> {
    let at = html.find(&format!("\"{source}\""))?;
    let start = html[..at].rfind("<img")?;
    let end = html[at..].find('>')? + at + 1;
    Some((start, end))
}

/// The `files` property Teams writes for a shared OneDrive or SharePoint file.
pub(crate) fn files_property(files: &[FileReference]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|file| {
                let file_type = file
                    .name
                    .rsplit_once('.')
                    .map(|(_, extension)| extension.to_ascii_lowercase())
                    .unwrap_or_default();
                json!({
                    "@type": FILE_ITEMTYPE,
                    "version": 2,
                    "id": file.attachment_id,
                    "itemid": file.attachment_id,
                    "baseUrl": site_url(&file.content_url),
                    "type": file_type,
                    "fileType": file_type,
                    "title": file.name,
                    "fileName": file.name,
                    "state": "active",
                    "objectUrl": file.content_url,
                    "fileInfo": {
                        "itemId": null,
                        "fileUrl": file.content_url,
                        "siteUrl": site_url(&file.content_url),
                        "serverRelativeUrl": "",
                        "shareUrl": null,
                        "shareId": null,
                    },
                    "fileChicletState": {"serviceName": "p2p", "state": "active"},
                    "permissionScope": "users",
                })
            })
            .collect(),
    )
}

/// `https://tenant-my.sharepoint.com/personal/ann/` for a file under that site.
fn site_url(url: &str) -> String {
    SITE_SEGMENTS
        .iter()
        .find_map(|segment| {
            let start = url.find(segment)? + segment.len();
            let end = url[start..].find('/')? + start + 1;
            Some(url[..end].to_owned())
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uploaded(object_id: &str) -> AmsImage {
        AmsImage {
            object_id: object_id.into(),
            url: format!("https://ams.example/{object_id}"),
        }
    }

    #[test]
    fn an_uploaded_picture_keeps_its_alt_text() {
        let html = "<p><img alt=\"A &quot;red&quot; &lt;van&gt;\" src=\"../hostedContents/1/$value\"><img src=\"../hostedContents/2/$value\"></p>";
        let body = with_ams_images(html, &[uploaded("one"), uploaded("two")]);
        assert!(body.contains("itemid=\"one\" alt=\"A &quot;red&quot; &lt;van&gt;\">"));
        assert!(body.contains("itemid=\"two\" alt=\"image\">"));
        assert_eq!(body.matches("<img").count(), 2);
    }

    #[test]
    fn a_kept_graph_picture_becomes_the_teams_image_behind_it() {
        use base64::Engine as _;
        let ams = "https://eu-api.asm.skype.com/v1/objects/0-neu-d5-abc/views/imgpsh_fullsize";
        let id = base64::engine::general_purpose::STANDARD.encode(format!("id=x,type=1,url={ams}"));
        let media = format!(
            "<p><img src=\"https://graph.microsoft.com/v1.0/teams/t/channels/c/messages/1/hostedContents/{id}/$value\" alt=\"image\" width=\"300\" height=\"120\"></p>"
        );
        assert_eq!(
            graph_picture_as_ams(&media),
            "<p><img itemtype=\"http://schema.skype.com/AMSImage\" itemscope=\"\" src=\"https://eu-api.asm.skype.com/v1/objects/0-neu-d5-abc/views/imgo\" itemid=\"0-neu-d5-abc\" alt=\"image\" width=\"300\" height=\"120\"></p>"
        );
        let alt = format!(
            "<p><img src=\"https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/{id}/$value\" alt=\"a > b\"></p>"
        );
        assert!(graph_picture_as_ams(&alt).ends_with("alt=\"a &gt; b\"></p>"));
        let teams = "<p><img src=\"https://eu-api.asm.skype.com/v1/objects/0-a/views/imgo\"></p>";
        assert_eq!(graph_picture_as_ams(teams), teams);
        let emoji = format!("<img itemtype=\"{CUSTOM_ITEMTYPE}\" src=\"https://e.example/x\">");
        let text = format!("<p>above</p>{emoji}{media}<p>below</p>{media}");
        let written = graph_pictures_as_ams(&text);
        let picture = graph_picture_as_ams(&media);
        assert_eq!(
            written,
            format!("<p>above</p>{emoji}{picture}<p>below</p>{picture}")
        );
    }

    #[test]
    fn hosted_images_become_ams_images_in_place_or_last() {
        let html = r#"<p>a<img src="../hostedContents/2/$value" width="20">b</p>"#;
        let body = with_ams_images(html, &[uploaded("one"), uploaded("two")]);
        assert_eq!(
            body,
            r#"<p>a<img itemtype="http://schema.skype.com/AMSImage" itemscope="" src="https://ams.example/two" itemid="two" alt="image">b</p><p><img itemtype="http://schema.skype.com/AMSImage" itemscope="" src="https://ams.example/one" itemid="one" alt="image"></p>"#
        );
    }

    #[test]
    fn a_file_names_its_site() {
        let files = files_property(&[FileReference {
            attachment_id: "guid-1".into(),
            content_url:
                "https://contoso-my.sharepoint.com/personal/ann_contoso_com/Documents/Plan.DOCX"
                    .into(),
            name: "Plan.DOCX".into(),
        }]);
        assert_eq!(
            files[0]["baseUrl"],
            "https://contoso-my.sharepoint.com/personal/ann_contoso_com/"
        );
        assert_eq!(files[0]["fileType"], "docx");
        assert_eq!(
            files[0]["fileInfo"]["fileUrl"],
            "https://contoso-my.sharepoint.com/personal/ann_contoso_com/Documents/Plan.DOCX"
        );
    }
}

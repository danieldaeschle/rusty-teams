use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MentionTarget {
    User {
        user_id: String,
    },
    /// Shared contact info: it names a person without notifying them.
    Contact {
        user_id: String,
    },
    Channel {
        channel_id: String,
    },
    Team {
        team_id: String,
    },
    Everyone {
        chat_id: String,
    },
    Tag {
        tag_id: String,
    },
    /// An app's bot; `app_id` is unknown for a mention read back from a stored message.
    Bot {
        bot_id: String,
        app_id: Option<String>,
    },
}

/// `id` matches the `<at id="n">` tag in the html body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMention {
    pub id: u32,
    pub text: String,
    pub target: MentionTarget,
}

impl OutgoingMention {
    pub fn to_json(&self) -> Value {
        let mentioned = match &self.target {
            MentionTarget::User { user_id } | MentionTarget::Contact { user_id } => json!({
                "user": {"id": user_id, "displayName": self.text, "userIdentityType": "aadUser"}
            }),
            MentionTarget::Channel { channel_id } => json!({
                "conversation": {"id": channel_id, "displayName": self.text, "conversationIdentityType": "channel"}
            }),
            MentionTarget::Team { team_id } => json!({
                "conversation": {"id": team_id, "displayName": self.text, "conversationIdentityType": "team"}
            }),
            MentionTarget::Everyone { chat_id } => json!({
                "conversation": {"id": chat_id, "displayName": self.text, "conversationIdentityType": "chat"}
            }),
            MentionTarget::Tag { tag_id } => json!({
                "tag": {"id": tag_id, "displayName": self.text}
            }),
            MentionTarget::Bot { bot_id, .. } => json!({
                "application": {"id": bot_id, "displayName": self.text, "applicationIdentityType": "bot"}
            }),
        };
        json!({"id": self.id, "mentionText": self.text, "mentioned": mentioned})
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedImage {
    pub content_type: String,
    pub bytes: Arc<Vec<u8>>,
}

/// `attachment_id` is the GUID inside the file's eTag; it matches the `<attachment id>` tag in the html body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReference {
    pub attachment_id: String,
    pub content_url: String,
    pub name: String,
}

/// A quote or card attachment of an edited message, sent back unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptAttachment {
    pub id: String,
    pub content_type: Option<String>,
    pub content: Option<String>,
    pub content_url: Option<String>,
    pub name: Option<String>,
    pub teams_app_id: Option<String>,
}

/// A card that an app made for the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingCard {
    pub id: String,
    pub app_id: String,
    pub app_name: String,
    pub app_icon: Option<String>,
    pub content_type: String,
    /// The card as JSON.
    pub content: String,
}

impl OutgoingCard {
    pub fn attachment(&self) -> Value {
        json!({
            "id": self.id,
            "contentType": self.content_type,
            "content": self.content,
            "teamsAppId": self.app_id,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageExtras {
    pub images: Vec<HostedImage>,
    pub files: Vec<FileReference>,
    pub cards: Vec<OutgoingCard>,
    /// How many of `files`, from the end, an edit adds to those the message has.
    pub new_file_count: usize,
    /// The URLs of the message's pictures that the edited text has at their place, or no longer
    /// has. An edit puts every other picture back itself.
    pub placed_pictures: Vec<String>,
    /// The ids of the message's files that an edit takes out.
    pub removed_files: Vec<String>,
    pub kept: Vec<KeptAttachment>,
    /// Graph `importance`: `"high"` or `"urgent"`, absent for a standard message.
    pub importance: Option<&'static str>,
    /// The link preview, kept on the cached copy before its own PUT reaches the server.
    pub links_json: Option<String>,
    /// A reply in a thread that goes to the chat as well.
    pub share_in_main: bool,
    /// Only the author and the moderators answer the post. Graph cannot send that.
    pub limit_replies: bool,
    /// A new post goes to these channels as well. Graph cannot send that.
    pub cross_post_channels: Vec<String>,
    /// The chat service keeps it with the message, see `Remote::find_posted`.
    pub client_message_id: Option<String>,
}

impl MessageExtras {
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
            && self.files.is_empty()
            && self.cards.is_empty()
            && self.kept.is_empty()
    }

    pub fn new_files(&self) -> &[FileReference] {
        &self.files[self.files.len().saturating_sub(self.new_file_count)..]
    }

    pub fn kept_html(&self) -> String {
        self.kept
            .iter()
            .map(|kept| format!("<attachment id=\"{}\"></attachment>", kept.id))
            .collect()
    }

    pub fn cards_html(&self) -> String {
        self.cards
            .iter()
            .map(|card| format!("<attachment id=\"{}\"></attachment>", card.id))
            .collect()
    }

    pub fn files_html(&self) -> String {
        self.files
            .iter()
            .map(|file| format!("<attachment id=\"{}\"></attachment>", file.attachment_id))
            .collect()
    }
}

fn extras_html(html: &str, extras: &MessageExtras) -> String {
    let mut content = extras.kept_html();
    content.push_str(html);
    for index in 1..=extras.images.len() {
        let source = format!("src=\"../hostedContents/{index}/$value\"");
        if !html.contains(&source) {
            content.push_str(&format!("<p><img {source}></p>"));
        }
    }
    content.push_str(&extras.cards_html());
    content.push_str(&extras.files_html());
    content
}

pub fn hosted_image_order(html: &str, extras: &MessageExtras) -> Vec<usize> {
    const PREFIX: &str = "../hostedContents/";
    const SUFFIX: &str = "/$value";
    let content = extras_html(html, extras);
    content
        .match_indices(PREFIX)
        .filter_map(|(position, _)| {
            let rest = &content[position + PREFIX.len()..];
            let (digits, tail) =
                rest.split_at(rest.find(|character: char| !character.is_ascii_digit())?);
            if !tail.starts_with(SUFFIX) {
                return None;
            }
            let index = digits.parse::<usize>().ok()?;
            (1..=extras.images.len())
                .contains(&index)
                .then(|| index - 1)
        })
        .collect()
}

pub(crate) fn message_body(
    html: &str,
    mentions: &[OutgoingMention],
    extras: &MessageExtras,
) -> Value {
    let mut body = json!({"body": {"contentType": "html", "content": extras_html(html, extras)}});
    if !mentions.is_empty() {
        body["mentions"] = Value::Array(mentions.iter().map(OutgoingMention::to_json).collect());
    }
    if !extras.images.is_empty() {
        body["hostedContents"] = Value::Array(
            extras
                .images
                .iter()
                .enumerate()
                .map(|(index, image)| {
                    json!({
                        "@microsoft.graph.temporaryId": (index + 1).to_string(),
                        "contentBytes": STANDARD.encode(image.bytes.as_slice()),
                        "contentType": image.content_type,
                    })
                })
                .collect(),
        );
    }
    if !(extras.files.is_empty()
        && extras.cards.is_empty()
        && extras.kept.is_empty()
        && extras.removed_files.is_empty())
    {
        let kept = extras.kept.iter().map(|kept| {
            let mut attachment = json!({
                "id": kept.id,
                "contentType": kept.content_type,
                "content": kept.content,
                "contentUrl": kept.content_url,
                "name": kept.name,
            });
            if let Some(app_id) = &kept.teams_app_id {
                attachment["teamsAppId"] = json!(app_id);
            }
            attachment
        });
        let cards = extras.cards.iter().map(OutgoingCard::attachment);
        let files = extras.files.iter().map(|file| {
            json!({
                "id": file.attachment_id,
                "contentType": "reference",
                "contentUrl": file.content_url,
                "name": file.name,
            })
        });
        body["attachments"] = Value::Array(kept.chain(cards).chain(files).collect());
    }
    if let Some(importance) = extras.importance {
        body["importance"] = json!(importance);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(id: u32, text: &str, target: MentionTarget) -> OutgoingMention {
        OutgoingMention {
            id,
            text: text.to_owned(),
            target,
        }
    }

    #[test]
    fn user_mention_matches_the_documented_payload() {
        let value = mention(
            0,
            "Ada",
            MentionTarget::User {
                user_id: "u1".into(),
            },
        )
        .to_json();
        assert_eq!(
            value,
            json!({"id": 0, "mentionText": "Ada", "mentioned": {"user": {"id": "u1", "displayName": "Ada", "userIdentityType": "aadUser"}}})
        );
    }

    #[test]
    fn channel_and_team_mentions_use_conversation_identity() {
        let channel = mention(
            1,
            "General",
            MentionTarget::Channel {
                channel_id: "19:c".into(),
            },
        )
        .to_json();
        let team = mention(
            2,
            "Squad",
            MentionTarget::Team {
                team_id: "t".into(),
            },
        )
        .to_json();
        assert_eq!(
            channel["mentioned"]["conversation"]["conversationIdentityType"],
            "channel"
        );
        assert_eq!(
            team["mentioned"]["conversation"]["conversationIdentityType"],
            "team"
        );
        assert_eq!(team["mentioned"]["conversation"]["id"], "t");
    }

    #[test]
    fn everyone_and_tag_mentions_match_the_documented_payload() {
        let everyone = mention(
            0,
            "Everyone",
            MentionTarget::Everyone {
                chat_id: "19:g@thread.v2".into(),
            },
        )
        .to_json();
        assert_eq!(
            everyone["mentioned"],
            json!({"conversation": {"id": "19:g@thread.v2", "displayName": "Everyone", "conversationIdentityType": "chat"}})
        );
        let tag = mention(
            1,
            "Designers",
            MentionTarget::Tag {
                tag_id: "tag-1".into(),
            },
        )
        .to_json();
        assert_eq!(
            tag,
            json!({"id": 1, "mentionText": "Designers", "mentioned": {"tag": {"id": "tag-1", "displayName": "Designers"}}})
        );
    }

    #[test]
    fn bot_mention_matches_the_documented_payload() {
        let bot = mention(
            0,
            "Wiki",
            MentionTarget::Bot {
                bot_id: "b1".into(),
                app_id: Some("app-1".into()),
            },
        )
        .to_json();
        assert_eq!(
            bot["mentioned"],
            json!({"application": {"id": "b1", "displayName": "Wiki", "applicationIdentityType": "bot"}})
        );
    }

    #[test]
    fn body_without_mentions_has_no_mentions_key() {
        let none = MessageExtras::default();
        assert!(
            message_body("<p>x</p>", &[], &none)
                .get("mentions")
                .is_none()
        );
        let with = message_body(
            "<at id=\"0\">A</at>",
            &[mention(
                0,
                "A",
                MentionTarget::User {
                    user_id: "u".into(),
                },
            )],
            &none,
        );
        assert_eq!(with["mentions"].as_array().unwrap().len(), 1);
    }

    fn image(content_type: &str, bytes: &[u8]) -> HostedImage {
        HostedImage {
            content_type: content_type.to_owned(),
            bytes: Arc::new(bytes.to_vec()),
        }
    }

    #[test]
    fn importance_is_sent_like_teams() {
        let extras = MessageExtras {
            importance: Some("urgent"),
            ..MessageExtras::default()
        };
        assert_eq!(
            message_body("<p>x</p>", &[], &extras),
            json!({"body": {"contentType": "html", "content": "<p>x</p>"}, "importance": "urgent"})
        );
        assert!(
            message_body("<p>x</p>", &[], &MessageExtras::default())
                .get("importance")
                .is_none()
        );
    }

    #[test]
    fn taking_the_last_file_out_clears_the_attachments() {
        let extras = MessageExtras {
            removed_files: vec!["f1".into()],
            ..MessageExtras::default()
        };
        let body = message_body("<p>x</p>", &[], &extras);
        assert_eq!(body["attachments"], json!([]));
    }

    #[test]
    fn plain_body_has_no_hosted_contents_or_attachments() {
        let body = message_body("<p>x</p>", &[], &MessageExtras::default());
        assert_eq!(
            body,
            json!({"body": {"contentType": "html", "content": "<p>x</p>"}})
        );
    }

    #[test]
    fn images_go_after_the_text_with_matching_temporary_ids() {
        let extras = MessageExtras {
            new_file_count: 0,
            placed_pictures: Vec::new(),
            removed_files: Vec::new(),
            cards: Vec::new(),
            kept: Vec::new(),
            images: vec![image("image/png", &[1, 2, 3]), image("image/jpeg", &[4])],
            files: Vec::new(),
            importance: None,
            links_json: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            client_message_id: None,
        };
        let body = message_body("<p>hi</p>", &[], &extras);
        assert_eq!(
            body["body"]["content"],
            "<p>hi</p><p><img src=\"../hostedContents/1/$value\"></p><p><img src=\"../hostedContents/2/$value\"></p>"
        );
        assert_eq!(
            body["hostedContents"],
            json!([
                {"@microsoft.graph.temporaryId": "1", "contentBytes": "AQID", "contentType": "image/png"},
                {"@microsoft.graph.temporaryId": "2", "contentBytes": "BA==", "contentType": "image/jpeg"},
            ])
        );
        assert!(body.get("attachments").is_none());
    }

    #[test]
    fn hosted_image_order_follows_the_body_and_skips_other_images() {
        let extras = MessageExtras {
            new_file_count: 0,
            placed_pictures: Vec::new(),
            removed_files: Vec::new(),
            cards: Vec::new(),
            kept: Vec::new(),
            images: vec![
                image("image/png", &[1]),
                image("image/png", &[2]),
                image("image/png", &[3]),
            ],
            files: Vec::new(),
            importance: None,
            links_json: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            client_message_id: None,
        };
        let html = "a <img src=\"../hostedContents/3/$value\"> <img src=\"https://giphy.com/x.gif\"> <img src=\"../hostedContents/1/$value\">";
        assert_eq!(hosted_image_order(html, &extras), vec![2, 0, 1]);
        assert_eq!(hosted_image_order("<p>none</p>", &extras), vec![0, 1, 2]);
    }

    #[test]
    fn images_already_placed_in_the_text_are_not_appended_again() {
        let extras = MessageExtras {
            new_file_count: 0,
            placed_pictures: Vec::new(),
            removed_files: Vec::new(),
            cards: Vec::new(),
            kept: Vec::new(),
            images: vec![image("image/png", &[1]), image("image/png", &[2])],
            files: Vec::new(),
            importance: None,
            links_json: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            client_message_id: None,
        };
        let body = message_body("a <img src=\"../hostedContents/2/$value\"> b", &[], &extras);
        assert_eq!(
            body["body"]["content"],
            "a <img src=\"../hostedContents/2/$value\"> b<p><img src=\"../hostedContents/1/$value\"></p>"
        );
        assert_eq!(body["hostedContents"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn an_edit_keeps_the_original_files_and_image_elements() {
        let extras = MessageExtras {
            new_file_count: 0,
            placed_pictures: Vec::new(),
            removed_files: Vec::new(),
            cards: Vec::new(),
            kept: Vec::new(),
            images: Vec::new(),
            files: vec![FileReference {
                attachment_id: "G1".into(),
                content_url: "https://x/a.pdf".into(),
                name: "a.pdf".into(),
            }],
            importance: None,
            links_json: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            client_message_id: None,
        };
        let original_image = "<img src=\"https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/9/$value\">";
        let body = message_body(&format!("<p>new</p>{original_image}"), &[], &extras);
        assert_eq!(
            body["body"]["content"],
            format!("<p>new</p>{original_image}<attachment id=\"G1\"></attachment>")
        );
        assert_eq!(body["attachments"][0]["id"], "G1");
        assert!(body.get("hostedContents").is_none());
    }

    #[test]
    fn an_edit_sends_the_quote_back_unchanged_before_the_text() {
        let extras = MessageExtras {
            new_file_count: 0,
            placed_pictures: Vec::new(),
            removed_files: Vec::new(),
            images: Vec::new(),
            files: Vec::new(),
            cards: Vec::new(),
            kept: vec![KeptAttachment {
                id: "Q1".into(),
                content_type: Some("messageReference".into()),
                content: Some("{\"messageId\":\"Q1\"}".into()),
                content_url: None,
                name: None,
                teams_app_id: None,
            }],
            importance: None,
            links_json: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            client_message_id: None,
        };
        let body = message_body("<p>new</p>", &[], &extras);
        assert_eq!(
            body["body"]["content"],
            "<attachment id=\"Q1\"></attachment><p>new</p>"
        );
        assert_eq!(body["attachments"][0]["contentType"], "messageReference");
        assert_eq!(body["attachments"][0]["content"], "{\"messageId\":\"Q1\"}");
    }

    #[test]
    fn files_become_reference_attachments_with_a_tag_in_the_html() {
        let extras = MessageExtras {
            new_file_count: 0,
            placed_pictures: Vec::new(),
            removed_files: Vec::new(),
            cards: Vec::new(),
            kept: Vec::new(),
            images: Vec::new(),
            files: vec![FileReference {
                attachment_id: "AAAA-1111".into(),
                content_url: "https://contoso.sharepoint.com/Plan.docx".into(),
                name: "Plan.docx".into(),
            }],
            importance: None,
            links_json: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            client_message_id: None,
        };
        let body = message_body("", &[], &extras);
        assert_eq!(
            body["body"]["content"],
            "<attachment id=\"AAAA-1111\"></attachment>"
        );
        assert_eq!(
            body["attachments"],
            json!([{
                "id": "AAAA-1111",
                "contentType": "reference",
                "contentUrl": "https://contoso.sharepoint.com/Plan.docx",
                "name": "Plan.docx",
            }])
        );
        assert!(body.get("hostedContents").is_none());
    }
}

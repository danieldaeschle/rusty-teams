use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::collections::{HashMap, HashSet};

use graph::{KeptAttachment, MentionTarget, OutgoingMention};
use serde_json::{Value, json};
use store::MessageRecord;

use crate::markdown::escape_html;
use crate::preview::quote_preview;
use crate::stored::attachments;

const REPLY_ITEMTYPE: &str = "http://schema.skype.com/Reply";
const MENTION_ITEMTYPE: &str = "http://schema.skype.com/Mention";
/// The `mentionType` of a person whose contact info was shared.
pub(crate) const SHARED_CONTACT: &str = "share-contact";
pub(crate) const ORGID_PREFIX: &str = "8:orgid:";
const LIVE_PREFIX: &str = "8:live:";
const BOT_PREFIX: &str = "28:";
const FORMAT_VARIANT: &str = "TEAMS";

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TeamsQuote {
    pub html: String,
    pub quoted_message: Value,
}

/// Teams' `createBlockquoteTag`: no quote of a deleted message or without sender or name; the preview may be empty.
pub(crate) fn teams_quote(record: &MessageRecord) -> Option<TeamsQuote> {
    if record.deleted {
        return None;
    }
    let sender_mri = sender_mri(record)?;
    let sender_name = record
        .sender_name
        .as_deref()
        .filter(|name| !name.is_empty())?;
    let preview = quote_preview(&record.body_html, &attachments(record));
    let time = record.created_at.timestamp_millis();
    Some(render_quote(
        &record.message_id,
        Some(&sender_mri),
        Some(sender_name),
        Some(time),
        &preview,
    ))
}

/// The quotes a stored message or draft already has, by message id.
pub(crate) fn stored_quotes(html: &str) -> HashMap<String, TeamsQuote> {
    crate::native::inline_quotes(html)
        .map(|(_, quote, time)| {
            let rendered = render_quote(
                &quote.message_id,
                quote.sender_mri.as_deref(),
                quote.sender_name.as_deref(),
                time.or_else(|| quote.message_id.parse().ok()),
                &quote.preview,
            );
            (quote.message_id, rendered)
        })
        .collect()
}

fn quoted_entry(id: &str, mri: Option<&str>, time: Option<i64>) -> Value {
    let mut entry = json!({"messageId": id});
    if let Some(sender) = mri {
        entry["sender"] = json!(sender);
    }
    if let Some(time) = time {
        entry["time"] = json!(time);
    }
    entry
}

pub(crate) fn render_quote(
    id: &str,
    mri: Option<&str>,
    name: Option<&str>,
    time: Option<i64>,
    preview: &str,
) -> TeamsQuote {
    let mut html = format!(
        "<blockquote itemscope=\"\" itemtype=\"{REPLY_ITEMTYPE}\" itemid=\"{}\">",
        escape_html(id)
    );
    if name.is_some() || mri.is_some() {
        html.push_str("<strong itemprop=\"mri\"");
        if let Some(mri) = mri {
            html.push_str(&format!(" itemid=\"{}\"", escape_html(mri)));
        }
        html.push_str(&format!(
            ">{}</strong>",
            escape_html(name.unwrap_or_default())
        ));
    }
    if let Some(time) = time {
        html.push_str(&format!(
            "<span itemprop=\"time\" itemid=\"{time}\"></span>"
        ));
    }
    html.push_str(&format!(
        "<p itemprop=\"preview\">{}</p></blockquote>",
        escape_html(preview)
    ));
    TeamsQuote {
        html,
        quoted_message: quoted_entry(id, mri, time),
    }
}

/// Render the edited chatsvc body and its matching `properties.qtdMsgs` JSON.
pub fn chatsvc_kept_html(
    kept: &[KeptAttachment],
    body_html: &str,
    user_prefix: &str,
) -> (String, Option<String>) {
    let mut html = String::new();
    let mut quoted = Vec::new();
    let mut seen = HashSet::new();
    let mut text = body_html;
    for (rest, quote, time) in crate::native::inline_quotes(body_html) {
        text = rest;
        let id = &quote.message_id;
        if seen.insert(id.clone()) {
            let rendered = render_quote(
                id,
                quote.sender_mri.as_deref(),
                quote.sender_name.as_deref(),
                time.or_else(|| id.parse().ok()),
                &quote.preview,
            );
            html.push_str(&rendered.html);
            quoted.push(rendered.quoted_message);
        }
    }
    for attachment in kept {
        let reference = if attachment.content_type.as_deref() == Some("messageReference") {
            attachment.content.as_deref().and_then(|content| {
                serde_json::from_str::<Value>(content)
                    .inspect_err(|error| {
                        log::warn!("cannot read edited message reference: {error}")
                    })
                    .ok()
            })
        } else {
            None
        };
        let Some(content) = reference else {
            html.push_str(&format!(
                "<attachment id=\"{}\"></attachment>",
                escape_html(&attachment.id)
            ));
            continue;
        };
        let id = content["messageId"].as_str().unwrap_or(&attachment.id);
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let sender = &content["messageSender"];
        let (identity, prefix) = if sender["application"].is_object() {
            (&sender["application"], BOT_PREFIX)
        } else {
            (&sender["user"], user_prefix)
        };
        let mri = identity["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| prefixed_mri(id, prefix));
        let quote = render_quote(
            id,
            mri.as_deref(),
            identity["displayName"].as_str(),
            id.parse().ok(),
            content["messagePreview"].as_str().unwrap_or_default(),
        );
        html.push_str(&quote.html);
        quoted.push(quote.quoted_message);
    }
    html.push_str(text);
    (
        html,
        (!quoted.is_empty()).then(|| Value::Array(quoted).to_string()),
    )
}

/// The `properties` Teams' `sendMessageInConv` writes; `None` when a mention has no chatsvc shape here.
pub(crate) fn message_properties(
    quotes: &[TeamsQuote],
    mentions: &[OutgoingMention],
    importance: Option<&str>,
    files: &Value,
) -> Option<Value> {
    let mention_entries = mention_entries(mentions)?;
    let quoted: Vec<Value> = quotes
        .iter()
        .map(|quote| quote.quoted_message.clone())
        .collect();
    Some(json!({
        "importance": importance.unwrap_or_default(),
        "links": "[]",
        "mentions": Value::Array(mention_entries).to_string(),
        "onbehalfof": null,
        "files": files.to_string(),
        "qtdMsgs": Value::Array(quoted).to_string(),
        "formatVariant": FORMAT_VARIANT,
    }))
}

/// The chatsvc `mentions` entries; `None` for a team or tag mention that has only its Graph id.
pub(crate) fn mention_entries(mentions: &[OutgoingMention]) -> Option<Vec<Value>> {
    mentions.iter().map(mention_entry).collect()
}

fn mention_entry(mention: &OutgoingMention) -> Option<Value> {
    let (mri, mention_type) = match &mention.target {
        MentionTarget::User { user_id } => (prefixed_mri(user_id, ORGID_PREFIX), "person"),
        MentionTarget::Contact { user_id } => (prefixed_mri(user_id, ORGID_PREFIX), SHARED_CONTACT),
        MentionTarget::Everyone { chat_id } => (chat_id.clone(), "everyone"),
        MentionTarget::Channel { channel_id } => (channel_id.clone(), "channel"),
        MentionTarget::Bot { bot_id, .. } => (chatsvc::bot_mri(bot_id), "bot"),
        MentionTarget::Team { team_id } if team_id.starts_with("19:") => (team_id.clone(), "team"),
        MentionTarget::Tag { tag_id } if chatsvc_tag_id(tag_id).is_none() => {
            (tag_id.clone(), "tag")
        }
        MentionTarget::Team { .. } | MentionTarget::Tag { .. } => return None,
    };
    let mut entry = json!({
        "@type": MENTION_ITEMTYPE,
        "itemid": mention.id.to_string(),
        "mri": mri,
        "mentionType": mention_type,
        "displayName": mention.text,
    });
    if let MentionTarget::Bot {
        app_id: Some(app_id),
        ..
    } = &mention.target
    {
        entry["appId"] = json!(app_id);
    }
    Some(entry)
}

/// The tag's id in the chat service, out of Graph's composite one (`{tenant}##{team}##{tag}` in
/// base64); `None` when `tag_id` is no composite one.
pub(crate) fn chatsvc_tag_id(tag_id: &str) -> Option<String> {
    let composite = String::from_utf8(STANDARD.decode(tag_id).ok()?).ok()?;
    let (_, tag) = composite.rsplit_once("##")?;
    Some(tag.to_owned())
}

pub(crate) fn chatsvc_mention_html(html: &str, mentions: &[OutgoingMention]) -> String {
    let mut converted = html.to_owned();
    for mention in mentions {
        converted = converted.replace(
            &format!("<at id=\"{}\">", mention.id),
            &format!(
                "<span itemscope=\"\" itemtype=\"{MENTION_ITEMTYPE}\" itemid=\"{}\">",
                mention.id
            ),
        );
    }
    converted.replace("</at>", "</span>")
}

fn sender_mri(record: &MessageRecord) -> Option<String> {
    match (&record.sender_id, &record.sender_application_id) {
        (Some(user_id), _) => Some(prefixed_mri(user_id, ORGID_PREFIX)),
        (None, Some(application_id)) => Some(prefixed_mri(application_id, BOT_PREFIX)),
        (None, None) => None,
    }
}

fn prefixed_mri(user_id: &str, prefix: &str) -> String {
    if user_id.contains(':') {
        user_id.to_owned()
    } else if prefix == LIVE_PREFIX {
        chatsvc::personal::mri_for_user_id(user_id)
    } else {
        format!("{prefix}{user_id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(id: &str, sender: Value) -> graph::KeptAttachment {
        graph::KeptAttachment {
            id: id.into(),
            content_type: Some("messageReference".into()),
            content: Some(
                json!({"messageId":id,"messageSender":sender,"messagePreview":"<ok> & yes"})
                    .to_string(),
            ),
            name: None,
            content_url: None,
            teams_app_id: None,
        }
    }

    #[test]
    fn edited_references_round_trip_through_native_sync() {
        for (sender, prefix, mri) in [
            (
                json!({"user":{"id":"ada","displayName":"A & B"}}),
                ORGID_PREFIX,
                "8:orgid:ada",
            ),
            (
                json!({"application":{"id":"bot","displayName":"A & B"}}),
                ORGID_PREFIX,
                "28:bot",
            ),
            (
                json!({"user":{"id":"28:bot","displayName":"A & B"}}),
                ORGID_PREFIX,
                "28:bot",
            ),
            (
                json!({"user":{"id":"ada","displayName":"A & B"}}),
                "8:live:",
                "8:live:ada",
            ),
            (
                json!({"user":{"id":"8:teamsvisitor:guest","displayName":"A & B"}}),
                ORGID_PREFIX,
                "8:teamsvisitor:guest",
            ),
            (
                json!({"user":{"id":"8:live:.cid.abc","displayName":"A & B"}}),
                ORGID_PREFIX,
                "8:live:.cid.abc",
            ),
            (
                json!({"user":{"id":"8:orgid:ada","displayName":"A & B"}}),
                "8:live:",
                "8:orgid:ada",
            ),
            (
                json!({"user":{"id":"8:legacy.skype","displayName":"A & B"}}),
                "8:live:",
                "8:legacy.skype",
            ),
            (json!({"user":{"displayName":"A & B"}}), ORGID_PREFIX, ""),
        ] {
            let (html, quoted) = chatsvc_kept_html(&[reference("42", sender)], "", prefix);
            let mut expected = json!({"messageId":"42","time":42});
            if !mri.is_empty() {
                expected["sender"] = json!(mri);
                assert!(html.contains(&format!("itemid=\"{mri}\"")));
            }
            assert_eq!(
                serde_json::from_str::<Value>(&quoted.unwrap()).unwrap(),
                json!([expected])
            );
            assert!(html.contains("A &amp; B</strong>"));
            assert!(html.contains("<span itemprop=\"time\" itemid=\"42\"></span>"));
            assert!(html.contains("&lt;ok&gt; &amp; yes"));
            let native = json!({"id":"43","messagetype":"RichText/Html","originalarrivaltime":"2026-10-01T00:00:00Z","content":html});
            let message = crate::native::graph_message("chat", &native).unwrap();
            let record = crate::message_record("chat", &message).unwrap();
            let kept = crate::edit_preserved(&record).kept;
            assert_eq!(chatsvc_kept_html(&kept, "", prefix).0, html);
        }
        chatsvc::personal::remember_mri("8:cached.skype.edit");
        let (html, quoted) = chatsvc_kept_html(
            &[reference(
                "42",
                json!({"user":{"id":"cached.skype.edit","displayName":"Cached"}}),
            )],
            "",
            "8:live:",
        );
        assert!(html.contains(r#"itemid="8:cached.skype.edit""#));
        assert_eq!(
            serde_json::from_str::<Value>(&quoted.unwrap()).unwrap()[0]["sender"],
            "8:cached.skype.edit"
        );
    }

    #[test]
    fn edit_keeps_inline_metadata_once_and_leaves_cards_alone() {
        let inline = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="old"><strong itemprop="mri" itemid="8:live:ada">Ada</strong><span itemprop="time" itemid="30"></span><p itemprop="preview">hello</p></blockquote>"#;
        let mut card = reference("card", Value::Null);
        card.content_type = Some("application/vnd.microsoft.card.adaptive".into());
        let (html, quoted) = chatsvc_kept_html(
            &[
                reference("old", Value::Null),
                reference("other", Value::Null),
                card,
            ],
            inline,
            "8:live:",
        );
        assert!(html.starts_with(
            r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="old">"#
        ));
        assert_eq!(html.matches("<blockquote").count(), 2);
        assert_eq!(html.matches("<strong").count(), 1);
        assert!(html.ends_with(r#"<attachment id="card"></attachment>"#));
        assert_eq!(
            serde_json::from_str::<Value>(&quoted.unwrap()).unwrap(),
            json!([{"messageId":"old","sender":"8:live:ada","time":30},{"messageId":"other"}])
        );
    }

    fn mention(id: u32, target: MentionTarget) -> OutgoingMention {
        OutgoingMention {
            id,
            text: "Ada".into(),
            target,
        }
    }

    fn quote() -> TeamsQuote {
        TeamsQuote {
            html: String::new(),
            quoted_message: json!({"messageId": "1"}),
        }
    }

    #[test]
    fn a_quote_reply_gets_the_teams_property_set() {
        let properties = message_properties(&[quote()], &[], None, &json!([])).unwrap();
        assert_eq!(
            properties,
            json!({
                "importance": "",
                "links": "[]",
                "mentions": "[]",
                "onbehalfof": null,
                "files": "[]",
                "qtdMsgs": "[{\"messageId\":\"1\"}]",
                "formatVariant": "TEAMS",
            })
        );
    }

    #[test]
    fn person_mentions_become_teams_spans_and_a_mentions_property() {
        let mentions = [mention(
            0,
            MentionTarget::User {
                user_id: "user-ada".into(),
            },
        )];
        let html = chatsvc_mention_html("hi <at id=\"0\">Ada</at>", &mentions);
        assert_eq!(
            html,
            "hi <span itemscope=\"\" itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Ada</span>"
        );
        let properties =
            message_properties(&[quote()], &mentions, Some("high"), &json!([])).unwrap();
        assert_eq!(properties["importance"], "high");
        assert_eq!(properties["qtdMsgs"], "[{\"messageId\":\"1\"}]");
        let entries: Value =
            serde_json::from_str(properties["mentions"].as_str().unwrap()).unwrap();
        assert_eq!(
            entries,
            json!([{
                "@type": "http://schema.skype.com/Mention",
                "itemid": "0",
                "mri": "8:orgid:user-ada",
                "mentionType": "person",
                "displayName": "Ada",
            }])
        );
    }

    #[test]
    fn an_everyone_mention_names_the_chat_itself() {
        let everyone = mention(
            0,
            MentionTarget::Everyone {
                chat_id: "19:g@thread.v2".into(),
            },
        );
        let entries = mention_entries(&[everyone]).unwrap();
        assert_eq!(entries[0]["mri"], "19:g@thread.v2");
        assert_eq!(entries[0]["mentionType"], "everyone");
    }

    #[test]
    fn a_channel_mention_names_the_channel_thread() {
        let channel = mention(
            1,
            MentionTarget::Channel {
                channel_id: "19:c@thread.tacv2".into(),
            },
        );
        let entries = mention_entries(&[channel]).unwrap();
        assert_eq!(entries[0]["mri"], "19:c@thread.tacv2");
        assert_eq!(entries[0]["mentionType"], "channel");
        assert_eq!(entries[0]["itemid"], "1");
    }

    #[test]
    fn a_bot_mention_names_the_bot_and_its_app() {
        let bot = mention(
            0,
            MentionTarget::Bot {
                bot_id: "b1".into(),
                app_id: Some("app-1".into()),
            },
        );
        assert_eq!(
            mention_entries(&[bot]).unwrap(),
            [json!({
                "@type": "http://schema.skype.com/Mention",
                "itemid": "0",
                "mri": "28:b1",
                "appId": "app-1",
                "mentionType": "bot",
                "displayName": "Ada",
            })]
        );
    }

    #[test]
    fn team_and_tag_mentions_need_their_chatsvc_ids() {
        let composite = STANDARD.encode("tenant##team-1##tag-1");
        assert_eq!(chatsvc_tag_id(&composite).as_deref(), Some("tag-1"));
        assert_eq!(chatsvc_tag_id("tag-1"), None);
        let team = |team_id: &str| MentionTarget::Team {
            team_id: team_id.into(),
        };
        let tag = |tag_id: &str| MentionTarget::Tag {
            tag_id: tag_id.into(),
        };
        for target in [team("team-1"), tag(&composite)] {
            let mentions = [mention(0, target)];
            assert!(message_properties(&[quote()], &mentions, None, &json!([])).is_none());
        }
        for (target, mri, kind) in [
            (
                team("19:squad@thread.tacv2"),
                "19:squad@thread.tacv2",
                "team",
            ),
            (tag("tag-1"), "tag-1", "tag"),
        ] {
            let entries = mention_entries(&[mention(0, target)]).unwrap();
            assert_eq!(entries[0]["mri"], mri);
            assert_eq!(entries[0]["mentionType"], kind);
        }
    }

    #[test]
    fn a_bot_sender_is_quoted_with_its_28_mri() {
        let record = MessageRecord {
            message_id: "5".into(),
            sender_name: Some("Echo".into()),
            sender_application_id: Some("app-1".into()),
            body_html: "<p>pong</p>".into(),
            ..MessageRecord::default()
        };
        let quote = teams_quote(&record).unwrap();
        assert_eq!(quote.quoted_message["sender"], "28:app-1");
        assert!(quote.html.contains("itemid=\"28:app-1\">Echo</strong>"));
    }

    #[test]
    fn an_image_only_message_is_quoted_with_a_camera() {
        let record = MessageRecord {
            message_id: "7".into(),
            sender_id: Some("user-ada".into()),
            sender_name: Some("Ada".into()),
            body_html:
                r#"<p><img src="https://graph.microsoft.com/v1.0/x/$value" alt="image"></p>"#.into(),
            ..MessageRecord::default()
        };
        let quote = teams_quote(&record).unwrap();
        assert!(quote.html.contains("<p itemprop=\"preview\">\u{1F4F7}</p>"));
    }

    #[test]
    fn a_forward_without_text_is_still_quoted_with_an_empty_preview() {
        let record = MessageRecord {
            message_id: "8".into(),
            sender_id: Some("user-ada".into()),
            sender_name: Some("Ada".into()),
            body_html: r#"<attachment id="1792149081221"></attachment>"#.into(),
            attachments_json: r#"[{"content_type":"forwardedMessageReference","name":null,"url":null,"text":null,"size":null,"quote":null,"id":"1792149081221","content":null}]"#.into(),
            ..MessageRecord::default()
        };
        let quote = teams_quote(&record).unwrap();
        assert!(quote.html.contains("<p itemprop=\"preview\"></p>"));
        let deleted = MessageRecord {
            deleted: true,
            ..record
        };
        assert!(teams_quote(&deleted).is_none());
    }
}

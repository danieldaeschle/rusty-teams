use crate::chat_send::{put_cards, stored_card_marks};
use chatsvc::{ConversationRef, ScheduledDraft};
use chrono::{DateTime, Utc};
use graph::OutgoingCard;
use graph::{FileReference, HostedImage};
use serde_json::Value;
use store::MessageImportance;

use crate::actions::{RecoveredChat, is_meeting_thread};
use crate::chat_send::with_ams_images;
use crate::compose_drafts::{ComposeContent, compose_content_with_extras};
use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::mentions::{MentionInput, ensure_allowed_in_chat};
use crate::remote::Remote;
use crate::reply_limit::{AUTHOR_AND_OWNERS, REPLY_PERMISSION};
use crate::teams_quote::{stored_quotes, teams_quote};

pub const NOTES_CHAT_ID: &str = "48:notes";

/// What a scheduled message has besides its text.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScheduledExtras<'a> {
    pub quoted_ids: &'a [String],
    /// Uploaded already: Teams only gets their links.
    pub files: &'a [FileReference],
    /// In the order of their `../hostedContents/{n}/$value` places in the text.
    pub images: &'a [HostedImage],
    pub cards: &'a [OutgoingCard],
    /// Only the author and the moderators answer the post.
    pub limit_replies: bool,
}

const REPLY_ITEMTYPE: &str = "http://schema.skype.com/Reply";
const EMOJI_ITEMTYPES: [&str; 2] = [
    "http://schema.skype.com/Emoji",
    crate::emoticon_tags::CUSTOM_ITEMTYPE,
];

/// The pictures of a scheduled message as Teams stored them, without those of its quotes. The
/// compose box cannot hold them, so an edit puts them back after the text.
pub fn scheduled_pictures(html: &str) -> String {
    let mut own = String::new();
    let mut rest = html;
    while let Some(start) = rest.find("<blockquote") {
        let tag_end = rest[start..]
            .find('>')
            .map_or(rest.len(), |end| start + end);
        let end = rest[start..]
            .find("</blockquote>")
            .map_or(rest.len(), |end| start + end);
        let quoted = rest[start..tag_end].contains(REPLY_ITEMTYPE);
        own.push_str(&rest[..if quoted { start } else { end }]);
        rest = rest[end..].strip_prefix("</blockquote>").unwrap_or("");
    }
    own.push_str(rest);
    own.match_indices("<img")
        .filter_map(|(start, _)| {
            let end = own[start..].find('>')? + start + 1;
            let tag = &own[start..end];
            (!EMOJI_ITEMTYPES.iter().any(|emoji| tag.contains(emoji)))
                .then(|| format!("<p>{tag}</p>"))
        })
        .collect()
}

/// Puts back what an edit in the compose box cannot hold, so that the changed message does not
/// lose it: a message scheduled elsewhere can have a subject, a headline or an importance.
pub fn keep_scheduled_extras(draft: &ScheduledDraft, html: &mut String, properties: &mut Value) {
    const KEPT: [&str; 6] = [
        "subject",
        "title",
        "importance",
        "files",
        "cards",
        REPLY_PERMISSION,
    ];
    html.push_str(&scheduled_pictures(&draft.html));
    let stored = |name: &str| (draft.properties.get(name)).filter(|value| !value.is_null());
    for name in KEPT {
        if let Some(value) = stored(name) {
            properties[name] = value.clone();
        }
    }
    if let Some(links) = stored("links") {
        properties["links"] = chatsvc::links_in(links, html);
    }
    if let Some(cards) = stored("cards") {
        html.push_str(&stored_card_marks(cards));
    }
}

impl<R: Remote> SyncEngine<R> {
    pub async fn schedule_message(
        &self,
        conversation_id: &str,
        thread_root_id: Option<&str>,
        html: &str,
        mentions: &[MentionInput],
        send_at: DateTime<Utc>,
    ) -> Result<ScheduledDraft> {
        self.schedule_message_with_rekey(conversation_id, thread_root_id, html, mentions, send_at)
            .await
            .map(|(draft, _)| draft)
    }

    pub async fn schedule_message_with_rekey(
        &self,
        conversation_id: &str,
        thread_root_id: Option<&str>,
        html: &str,
        mentions: &[MentionInput],
        send_at: DateTime<Utc>,
    ) -> Result<(ScheduledDraft, Option<RecoveredChat>)> {
        self.schedule_message_with_extras(
            conversation_id,
            thread_root_id,
            html,
            mentions,
            ScheduledExtras::default(),
            send_at,
        )
        .await
    }

    pub async fn schedule_message_with_extras(
        &self,
        conversation_id: &str,
        thread_root_id: Option<&str>,
        html: &str,
        mentions: &[MentionInput],
        extras: ScheduledExtras<'_>,
        send_at: DateTime<Utc>,
    ) -> Result<(ScheduledDraft, Option<RecoveredChat>)> {
        let attempt = match self.inner_thread_id(conversation_id, thread_root_id) {
            Ok((id, conversation)) => {
                let html = self.with_uploaded_images(&id, html, extras.images).await?;
                let content = self
                    .scheduled_content(conversation_id, &conversation, &html, mentions, extras, "")
                    .await?;
                let name = self.display_name().await?;
                self.remote
                    .create_scheduled(&id, &content.html, &content.properties, send_at, &name)
                    .await
            }
            Err(error) => Err(error),
        };
        match attempt {
            Ok(draft) => Ok((draft, None)),
            Err(error) if thread_root_id.is_none() => {
                let chat = self.recover_one_on_one(conversation_id, error).await?;
                let html = self
                    .with_uploaded_images(&chat.conversation_id, html, extras.images)
                    .await?;
                let content = self
                    .scheduled_content(
                        &chat.conversation_id,
                        &Conversation::Chat,
                        &html,
                        mentions,
                        extras,
                        "",
                    )
                    .await?;
                let name = self.display_name().await?;
                let draft = self
                    .remote
                    .create_scheduled(
                        &chat.conversation_id,
                        &content.html,
                        &content.properties,
                        send_at,
                        &name,
                    )
                    .await?;
                Ok((draft, Some(chat)))
            }
            Err(error) => Err(error),
        }
    }

    pub async fn scheduled_messages(&self) -> Result<Vec<ScheduledDraft>> {
        let mut drafts = self.remote.scheduled_drafts().await?;
        drafts.sort_by_key(|draft| draft.send_at);
        Ok(drafts)
    }

    pub async fn update_scheduled(
        &self,
        draft: &ScheduledDraft,
        html: &str,
        mentions: &[MentionInput],
    ) -> Result<ScheduledDraft> {
        self.update_scheduled_with_quotes(draft, html, mentions, &[])
            .await
    }

    /// Only the text, the mentions and the quotes change, see `keep_scheduled_extras`.
    pub async fn update_scheduled_with_quotes(
        &self,
        draft: &ScheduledDraft,
        html: &str,
        mentions: &[MentionInput],
        quoted_ids: &[String],
    ) -> Result<ScheduledDraft> {
        let conversation_id = draft
            .inner_thread_id
            .split_once(";messageid=")
            .map_or(draft.inner_thread_id.as_str(), |(id, _)| id);
        let conversation = match self.resolve_stored(conversation_id) {
            Ok(Conversation::Channel { .. })
                if !draft.inner_thread_id.contains(";messageid=")
                    && is_meeting_thread(conversation_id) =>
            {
                Conversation::Chat
            }
            Ok(resolved) => resolved,
            Err(_) => Conversation::Chat,
        };
        let extras = ScheduledExtras {
            quoted_ids,
            ..Default::default()
        };
        let mut content = self
            .scheduled_content(
                conversation_id,
                &conversation,
                html,
                mentions,
                extras,
                &draft.html,
            )
            .await?;
        keep_scheduled_extras(draft, &mut content.html, &mut content.properties);
        let display_name = self.display_name().await?;
        self.remote
            .update_scheduled(draft, &content.html, &content.properties, &display_name)
            .await
    }

    /// Posts a scheduled message now exactly as Teams stored it, and then takes the scheduled one
    /// away. In this order nothing is lost: when only the second step fails, it still shows.
    pub async fn send_scheduled_as_stored(&self, draft: &ScheduledDraft) -> Result<()> {
        let (conversation_id, root_id) = match draft.inner_thread_id.split_once(";messageid=") {
            Some((conversation_id, root_id)) => (conversation_id, Some(root_id)),
            None => (draft.inner_thread_id.as_str(), None),
        };
        let conversation = match root_id {
            Some(root_id) => ConversationRef::channel_reply(conversation_id, root_id),
            None => match self.resolve_stored(conversation_id) {
                Ok(Conversation::Channel { .. }) if !is_meeting_thread(conversation_id) => {
                    ConversationRef::channel_root(conversation_id)
                }
                _ => ConversationRef::chat(conversation_id),
            },
        };
        // Trying again after only the second step failed must not post it once more.
        if !self.posted_scheduled.lock().unwrap().contains(&draft.id) {
            let name = self.display_name().await?;
            self.remote
                .post_chatsvc_message(
                    Some(&draft.client_message_id)
                        .filter(|id| !id.is_empty())
                        .map(String::as_str),
                    &conversation,
                    &draft.html,
                    &name,
                    &draft.properties,
                )
                .await?;
            (self.posted_scheduled.lock().unwrap()).insert(draft.id.clone());
        }
        self.cancel_scheduled(&draft.id).await?;
        if let Err(error) = self.fetch_newer(conversation_id).await {
            self.report(format!("cannot refresh after sending now: {error}"));
        }
        Ok(())
    }

    /// Uploads the pictures of the text and points to them. Teams keeps them with the thread, so
    /// they are there when the message goes out.
    async fn with_uploaded_images(
        &self,
        inner_thread_id: &str,
        html: &str,
        images: &[HostedImage],
    ) -> Result<String> {
        let uploaded = self.upload_images(inner_thread_id, images).await?;
        Ok(with_ams_images(html, &uploaded))
    }

    pub async fn cancel_scheduled(&self, draft_id: &str) -> Result<()> {
        self.remote.cancel_scheduled(draft_id).await
    }

    async fn scheduled_content(
        &self,
        conversation_id: &str,
        conversation: &Conversation,
        html: &str,
        mentions: &[MentionInput],
        ScheduledExtras {
            quoted_ids,
            files,
            cards,
            limit_replies,
            ..
        }: ScheduledExtras<'_>,
        saved_html: &str,
    ) -> Result<ComposeContent> {
        let mentions = match conversation {
            Conversation::Chat => {
                ensure_allowed_in_chat(mentions)?;
                self.with_bot_app_ids(conversation_id, mentions).await
            }
            Conversation::Channel { .. } => self.with_chatsvc_ids(mentions)?,
        };
        let quoted = if quoted_ids.is_empty() {
            Vec::new()
        } else {
            // A quote the draft already has stays, also when its message is not stored here.
            let mut saved = stored_quotes(saved_html);
            let known = self.store.messages_by_id(conversation_id, quoted_ids)?;
            quoted_ids
                .iter()
                .filter_map(|id| {
                    saved
                        .remove(id)
                        .or_else(|| known.get(id).and_then(teams_quote))
                })
                .collect()
        };
        let mut content =
            compose_content_with_extras(html, &mentions, MessageImportance::Normal, &quoted, files)
                .ok_or(Error::Unsupported(
                    "a team or tag mention in a scheduled message",
                ))?;
        put_cards(&mut content.html, &mut content.properties, cards);
        if limit_replies {
            content.properties[REPLY_PERMISSION] = AUTHOR_AND_OWNERS.into();
        }
        Ok(content)
    }

    fn inner_thread_id(
        &self,
        conversation_id: &str,
        thread_root_id: Option<&str>,
    ) -> Result<(String, Conversation)> {
        if conversation_id == NOTES_CHAT_ID {
            return Err(Error::Unsupported("schedule send in the notes chat"));
        }
        let resolved = self.resolve_stored(conversation_id)?;
        let conversation = match (&resolved, thread_root_id) {
            (Conversation::Chat, None) => ConversationRef::chat(conversation_id),
            (Conversation::Channel { .. }, None) => ConversationRef::channel_root(conversation_id),
            (Conversation::Channel { .. }, Some(root_id)) => {
                ConversationRef::channel_reply(conversation_id, root_id)
            }
            (Conversation::Chat, Some(_)) => {
                return Err(Error::Unsupported("a thread reply in a chat"));
            }
        };
        let effective = match (resolved, thread_root_id) {
            (Conversation::Channel { .. }, None) if is_meeting_thread(conversation_id) => {
                Conversation::Chat
            }
            (other, _) => other,
        };
        Ok((conversation.conversation_id(), effective))
    }

    pub(crate) async fn display_name(&self) -> Result<String> {
        self.ensure_display_name().await?;
        Ok(self.me().map(|me| me.display_name).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::scheduled_pictures;

    #[test]
    fn the_own_pictures_are_found_without_emoji_and_quotes() {
        let picture = r#"<img itemtype="http://schema.skype.com/AMSImage" src="https://x/1">"#;
        let emoji = r#"<img itemtype="http://schema.skype.com/Emoji" src="https://x/smile">"#;
        let quote = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="1"><p><img src="quoted"></p></blockquote>"#;
        let html = format!("{quote}<p>see {emoji}</p><blockquote>{picture}</blockquote>");
        assert_eq!(scheduled_pictures(&html), format!("<p>{picture}</p>"));
        assert_eq!(scheduled_pictures("<p>text</p>"), "");
        assert_eq!(scheduled_pictures(quote), "");
    }
}

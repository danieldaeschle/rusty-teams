use chatsvc::{ConversationRef, ScheduledDraft};
use chrono::{DateTime, Utc};
use store::MessageImportance;

use crate::actions::{RecoveredChat, is_meeting_thread};
use crate::compose_drafts::{ComposeContent, compose_content_with_quotes};
use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::mentions::{MentionInput, ensure_allowed_in_chat};
use crate::remote::Remote;
use crate::teams_quote::{stored_quotes, teams_quote};

pub const NOTES_CHAT_ID: &str = "48:notes";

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
        self.schedule_message_with_quotes(
            conversation_id,
            thread_root_id,
            html,
            mentions,
            &[],
            send_at,
        )
        .await
    }

    pub async fn schedule_message_with_quotes(
        &self,
        conversation_id: &str,
        thread_root_id: Option<&str>,
        html: &str,
        mentions: &[MentionInput],
        quoted_ids: &[String],
        send_at: DateTime<Utc>,
    ) -> Result<(ScheduledDraft, Option<RecoveredChat>)> {
        let attempt = match self.inner_thread_id(conversation_id, thread_root_id) {
            Ok((id, conversation)) => {
                let content = self
                    .scheduled_content(
                        conversation_id,
                        &conversation,
                        html,
                        mentions,
                        quoted_ids,
                        "",
                    )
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
                let content = self
                    .scheduled_content(
                        &chat.conversation_id,
                        &Conversation::Chat,
                        html,
                        mentions,
                        quoted_ids,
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
        let content = self
            .scheduled_content(
                conversation_id,
                &conversation,
                html,
                mentions,
                quoted_ids,
                &draft.html,
            )
            .await?;
        let display_name = self.display_name().await?;
        self.remote
            .update_scheduled(draft, &content.html, &content.properties, &display_name)
            .await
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
        quoted_ids: &[String],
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
        compose_content_with_quotes(html, &mentions, MessageImportance::Normal, &quoted).ok_or(
            Error::Unsupported("a team or tag mention in a scheduled message"),
        )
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

use chatsvc::{
    CallLogEntry, EventKind, ForwardResult, MessageEvent, MessageReminder, NewTab, PinnedMessage,
    PostFollowState, ReminderChange, SavedMessage, calllog::CALL_LOG_CONVERSATION,
};
use graph::MessageExtras;

use crate::draft::{Draft, Mark, MarkKind, sent_html};
use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::folders::tab_record;
use crate::message_link::{ChannelLinkInput, channel_message_link, chat_message_link};
use crate::remote::Remote;
use crate::scheduled::NOTES_CHAT_ID;

/// What is pinned at the top of a conversation. The tabs of a channel come with the team list.
#[derive(Debug, Clone, Default)]
pub struct Pinbar {
    pub messages: Vec<PinnedMessage>,
    pub tabs: Vec<store::ChannelTabRecord>,
}

fn recording_html(comment_markdown: &str, title: &str, url: &str) -> String {
    let link = Mark {
        range: 0..title.len(),
        kind: MarkKind::Link(url.to_owned()),
    };
    let link = Draft::inline(title, &[link]).to_html();
    match comment_markdown.trim() {
        "" => link,
        comment => format!("{}{link}", sent_html(comment)),
    }
}

/// What the user adds above a forwarded message.
pub fn forward_comment_html(markdown: &str) -> String {
    match markdown {
        "" => String::new(),
        markdown => sent_html(markdown),
    }
}

impl<R: Remote> SyncEngine<R> {
    /// `message_ids` holds 1 to 5 ids, oldest first.
    pub async fn forward_messages(
        &self,
        source_conversation_id: &str,
        target_conversation_id: &str,
        message_ids: &[String],
        comment_markdown: &str,
    ) -> Result<ForwardResult> {
        let result = self
            .remote
            .forward_messages(
                source_conversation_id,
                target_conversation_id,
                message_ids,
                &forward_comment_html(comment_markdown),
            )
            .await?;
        let refreshed = [result.thread_id.as_str(), target_conversation_id]
            .into_iter()
            .find(|conversation_id| self.resolve_stored(conversation_id).is_ok());
        if let Some(conversation_id) = refreshed
            && let Err(error) = self.fetch_newer(conversation_id).await
        {
            self.report(format!("cannot refresh a forward target: {error}"));
        }
        Ok(result)
    }

    /// Sends the link to a recording. With `grant` the people of the chat may watch it first;
    /// `people` are those of a chat that was created just now.
    pub async fn share_recording(
        &self,
        target_conversation_id: &str,
        people: &[String],
        (url, title): (&str, &str),
        comment_markdown: &str,
        grant: bool,
    ) -> Result<()> {
        if grant
            && matches!(
                self.resolve(target_conversation_id).await?,
                Conversation::Chat
            )
        {
            let file = graph::CloudFile {
                name: title.to_owned(),
                size: 0,
                web_url: url.to_owned(),
                drive_id: None,
                item_id: None,
                last_opened: None,
            };
            let file = self.remote.cloud_file_reference(&file).await?;
            if people.is_empty() {
                self.share_attachment(target_conversation_id, &file).await?;
            } else {
                let recipients: Vec<_> = people
                    .iter()
                    .cloned()
                    .map(graph::Recipient::ObjectId)
                    .collect();
                self.remote
                    .share_file(&file, &recipients, graph::ShareRole::Read)
                    .await?;
            }
        }
        let html = recording_html(comment_markdown, title, url);
        let extras = MessageExtras::default();
        self.send_message_with_extras(target_conversation_id, &html, None, &[], &extras)
            .await?;
        Ok(())
    }

    /// `root_id` is the channel root post id, `None` in chats.
    pub async fn set_saved(
        &self,
        conversation_id: &str,
        message_id: &str,
        root_id: Option<&str>,
        saved: bool,
    ) -> Result<()> {
        self.remote
            .set_saved(
                conversation_id,
                root_id.unwrap_or(message_id),
                message_id,
                saved,
            )
            .await
    }

    pub async fn set_post_followed(
        &self,
        channel_id: &str,
        root_id: &str,
        followed: bool,
    ) -> Result<Option<String>> {
        let my_user_id = self.my_user_id().await?;
        let annotation = self
            .remote
            .set_post_followed(&my_user_id, channel_id, root_id, followed)
            .await?;
        // The feed may never list an older thread again.
        let state = if followed {
            PostFollowState::ExplicitFollow
        } else {
            PostFollowState::ExplicitUnfollow
        };
        // Teams has the change already: a cache that cannot be written does not undo it.
        if let Err(error) = self
            .store
            .set_thread_follow(channel_id, root_id, state.code())
        {
            log::warn!("follow state of a thread not stored: {error}");
        }
        Ok(annotation)
    }

    pub async fn list_saved(&self) -> Result<Vec<SavedMessage>> {
        self.remote.list_saved().await
    }

    /// `root_id` is the channel root post id, `None` in chats.
    pub async fn write_message_reminder(
        &self,
        conversation_id: &str,
        message_id: &str,
        root_id: Option<&str>,
        change: ReminderChange,
    ) -> Result<()> {
        self.remote
            .write_message_reminder(
                conversation_id,
                root_id.unwrap_or(message_id),
                message_id,
                change,
            )
            .await
    }

    pub async fn list_message_reminders(&self) -> Result<Vec<MessageReminder>> {
        self.remote.list_message_reminders().await
    }

    pub async fn list_call_logs(&self) -> Result<Vec<CallLogEntry>> {
        Ok(self.call_log().await?.0)
    }

    /// The calls, and whether the retention policy of the organization took older ones away.
    pub async fn call_log(&self) -> Result<(Vec<CallLogEntry>, bool)> {
        let mut calls = self.remote.list_call_logs().await?;
        let listed = calls.len();
        if let Some(until) = self.store.retention_until(CALL_LOG_CONVERSATION)? {
            calls.retain(|call| call.started_at.timestamp_millis() > until);
        }
        let ends_early = calls.len() < listed;
        Ok((calls, ends_early))
    }

    /// Takes a call out of the history, on every device of the account.
    pub async fn delete_call_log(&self, message_ids: &[String]) -> Result<()> {
        self.remote.delete_call_log(message_ids).await
    }

    pub async fn pinbar(&self, conversation_id: &str) -> Result<Pinbar> {
        match self.resolve_stored(conversation_id)? {
            Conversation::Chat => {
                let bar = self.remote.chat_pinbar(conversation_id).await?;
                Ok(Pinbar {
                    messages: bar.messages,
                    tabs: bar.tabs.into_iter().map(tab_record).collect(),
                })
            }
            Conversation::Channel { team_id } => {
                let team_thread_id = self.post_thread_id(&team_id)?;
                let messages = self
                    .remote
                    .channel_pinned_posts(&team_thread_id, conversation_id)
                    .await?;
                Ok(Pinbar {
                    messages,
                    tabs: Vec::new(),
                })
            }
        }
    }

    pub async fn add_tab(&self, conversation_id: &str, tab: &NewTab) -> Result<()> {
        match self.resolve(conversation_id).await? {
            Conversation::Chat => self.remote.add_chat_tab(conversation_id, tab).await?,
            Conversation::Channel { team_id } => {
                let tab_id = (self.remote)
                    .add_channel_tab(&team_id, conversation_id, tab)
                    .await?;
                if let Some(tab_id) = tab_id {
                    let content = tab.target.content();
                    let mut tabs = self.store.channel_tabs(conversation_id)?;
                    tabs.push(store::ChannelTabRecord {
                        tab_id,
                        name: tab.name.clone(),
                        open_url: Some(content.url.to_owned()),
                        definition_id: content.app_id,
                    });
                    self.store.set_channel_tabs(conversation_id, &tabs)?;
                }
            }
        }
        self.announce_pins(conversation_id);
        Ok(())
    }

    pub async fn rename_tab(&self, conversation_id: &str, tab_id: &str, name: &str) -> Result<()> {
        match self.resolve(conversation_id).await? {
            Conversation::Chat => {
                self.remote
                    .rename_chat_tab(conversation_id, tab_id, name)
                    .await?
            }
            Conversation::Channel { team_id } => {
                self.remote
                    .rename_channel_tab(&team_id, conversation_id, tab_id, name)
                    .await?
            }
        }
        self.announce_pins(conversation_id);
        Ok(())
    }

    pub async fn remove_tab(&self, conversation_id: &str, tab_id: &str) -> Result<()> {
        match self.resolve(conversation_id).await? {
            Conversation::Chat => self.remote.remove_chat_tab(conversation_id, tab_id).await?,
            Conversation::Channel { team_id } => {
                self.remote
                    .remove_channel_tab(&team_id, conversation_id, tab_id)
                    .await?
            }
        }
        self.announce_pins(conversation_id);
        Ok(())
    }

    pub async fn pin_message(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        match self.resolve_stored(conversation_id)? {
            Conversation::Chat => self.remote.pin_message(conversation_id, message_id).await?,
            Conversation::Channel { team_id } => {
                self.set_post_pinned(&team_id, conversation_id, message_id, true)
                    .await?
            }
        }
        self.announce_pins(conversation_id);
        Ok(())
    }

    pub async fn unpin_message(
        &self,
        conversation_id: &str,
        message_id: &str,
        parent_id: Option<&str>,
    ) -> Result<()> {
        match self.resolve_stored(conversation_id)? {
            Conversation::Chat => {
                self.remote
                    .unpin_message(conversation_id, message_id, parent_id)
                    .await?
            }
            Conversation::Channel { team_id } => {
                self.set_post_pinned(&team_id, conversation_id, message_id, false)
                    .await?
            }
        }
        self.announce_pins(conversation_id);
        Ok(())
    }

    async fn set_post_pinned(
        &self,
        team_id: &str,
        channel_id: &str,
        post_id: &str,
        pinned: bool,
    ) -> Result<()> {
        let is_reply = self
            .store
            .messages_by_id(channel_id, &[post_id.to_owned()])?
            .get(post_id)
            .is_some_and(|record| record.reply_to_id.is_some());
        if is_reply {
            return Err(Error::Unsupported("pinning a channel reply"));
        }
        let team_thread_id = self.post_thread_id(team_id)?;
        self.remote
            .set_post_pinned(&team_thread_id, channel_id, post_id, pinned)
            .await
    }

    /// The Teams service names a team by its thread id, the id of its General channel; the store
    /// keeps Graph's group id. A team the user is not in has no General channel stored, so the id
    /// its listing gave counts, for requests about messages only.
    pub(crate) fn post_thread_id(&self, team_id: &str) -> Result<String> {
        match self.store.team_thread_id(team_id)? {
            Some(thread_id) => Ok(thread_id),
            None => (self.store.listed_team_thread_id(team_id)?)
                .ok_or_else(|| Error::UnknownConversation(team_id.to_owned())),
        }
    }

    pub async fn message_link(&self, conversation_id: &str, message_id: &str) -> Result<String> {
        let Conversation::Channel { team_id } = self.resolve(conversation_id).await? else {
            let notes_oid = if conversation_id == NOTES_CHAT_ID {
                Some(self.my_user_id().await?)
            } else {
                None
            };
            return Ok(chat_message_link(
                conversation_id,
                message_id,
                notes_oid.as_deref(),
            ));
        };
        let channel = self
            .store
            .channel(conversation_id)?
            .ok_or_else(|| Error::UnknownConversation(conversation_id.to_owned()))?;
        let team = self
            .store
            .team(&channel.team_id)?
            .ok_or_else(|| Error::UnknownConversation(team_id.clone()))?;
        let record = self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])?
            .remove(message_id)
            .ok_or(Error::Unsupported("a link to an uncached message"))?;
        let tenant_id = self.my_tenant_id().await?;
        Ok(channel_message_link(&ChannelLinkInput {
            tenant_id,
            group_id: team_id,
            channel_id: conversation_id.to_owned(),
            team_name: team.name,
            channel_name: channel.name,
            root_id: record
                .reply_to_id
                .clone()
                .unwrap_or_else(|| record.message_id.clone()),
            message_id: record.message_id,
            created_ms: record.created_at.timestamp_millis(),
        }))
    }

    pub fn handle_pin_event(&self, event: &MessageEvent) {
        if event.kind != EventKind::PinsChanged {
            return;
        }
        if let Some(conversation_id) = event.conversation_id.as_deref() {
            self.announce_pins(conversation_id);
        }
    }

    fn announce_pins(&self, conversation_id: &str) {
        let _ = self.events.send(CoreEvent::PinsChanged {
            conversation_id: conversation_id.to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_link_to_a_recording_keeps_its_title_and_address() {
        assert_eq!(
            super::recording_html("", "Plan [Q1]_2 * a", "https://contoso.example/a(1).mp4"),
            "<p><a href=\"https://contoso.example/a(1).mp4\">Plan [Q1]_2 * a</a></p>"
        );
        let html = super::recording_html("**Look**", "Plan", "https://contoso.example/r.mp4");
        assert_eq!(
            html,
            "<p><b>Look</b></p><p><a href=\"https://contoso.example/r.mp4\">Plan</a></p>"
        );
    }
}

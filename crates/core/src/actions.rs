use chatsvc::message_report::ReportReason;
use chatsvc::policy_case::{PolicyCase, PolicyDecision};
use chatsvc::{ChatApp, ConversationRef, bot_guid, read_horizon};
use chrono::{DateTime, Duration, Utc};
use graph::{
    FileReference, LinkAccess, MessageExtras, MessageTarget, OutgoingMention, Recipient, ShareRole,
    UploadDestination, UploadedFile, hosted_image_order,
};
use store::{ChatRecord, MessageRecord};

use crate::avatars::{GroupPicture, chat_picture_key};
use crate::chat_send::with_ams_images;
use crate::draft::sent_html;
use crate::engine::{Conversation, META_USER_ID, SyncEngine, error_status};
use crate::error::{Error, Result};
use crate::external_image::external_image_url;
use crate::hidden_chats::cleared_until_ms;
use crate::links::LinkPreview;
use crate::mapping::message_record;
use crate::mentions::{MentionInput, apply_mentions, ensure_allowed_in_chat};
use crate::notes_chat::is_notes_chat;
use crate::remote::Remote;
use crate::scheduled::NOTES_CHAT_ID;
use crate::teams_quote::{mention_entries, teams_quote};

/// Teams checks a link for so many people (`checkAccessRecipientsLimit`).
const MAX_LINK_CHECK_PEOPLE: usize = 30;

#[derive(Debug, Clone)]
pub struct SentMessage {
    pub record: MessageRecord,
    pub kept_target_draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredChat {
    pub conversation_id: String,
    pub kept_target_draft: bool,
}

impl<R: Remote> SyncEngine<R> {
    pub async fn send_message(
        &self,
        conversation_id: &str,
        markdown: &str,
        thread_root_id: Option<&str>,
    ) -> Result<MessageRecord> {
        self.send_message_with_mentions(conversation_id, markdown, thread_root_id, &[])
            .await
    }

    pub async fn send_message_with_mentions(
        &self,
        conversation_id: &str,
        markdown: &str,
        thread_root_id: Option<&str>,
        mentions: &[MentionInput],
    ) -> Result<MessageRecord> {
        self.send_message_with_extras(
            conversation_id,
            &sent_html(markdown),
            thread_root_id,
            mentions,
            &MessageExtras::default(),
        )
        .await
    }

    /// `html` is the message body; mentions are matched as `@name` in it.
    pub async fn send_message_with_extras(
        &self,
        conversation_id: &str,
        html: &str,
        thread_root_id: Option<&str>,
        mentions: &[MentionInput],
        extras: &MessageExtras,
    ) -> Result<MessageRecord> {
        self.send_message_with_rekey(conversation_id, html, thread_root_id, mentions, extras)
            .await
            .map(|sent| sent.record)
    }

    pub async fn send_message_with_rekey(
        &self,
        conversation_id: &str,
        html: &str,
        thread_root_id: Option<&str>,
        mentions: &[MentionInput],
        extras: &MessageExtras,
    ) -> Result<SentMessage> {
        let (conversation, unknown) = match self.resolve(conversation_id).await {
            // A flat send in a channel meeting's chat is sent to chatsvc under the meeting's
            // thread id, as Teams sends it. It is not a new channel post.
            Ok(Conversation::Channel { .. })
                if thread_root_id.is_none() && is_meeting_thread(conversation_id) =>
            {
                (Conversation::Chat, None)
            }
            Err(error @ Error::UnknownConversation(_)) if thread_root_id.is_none() => {
                (Conversation::Chat, Some(error))
            }
            result => (result?, None),
        };
        let mentions = match conversation {
            Conversation::Chat => self.with_bot_app_ids(conversation_id, mentions).await,
            Conversation::Channel { .. } => mentions.to_vec(),
        };
        let (html, mentions) = outgoing(&conversation, html, &mentions)?;
        let sent = match (conversation, thread_root_id) {
            (Conversation::Chat, None) => {
                let send = async |id: &str| {
                    let sent = self
                        .send_via_chatsvc(
                            &ConversationRef::chat(id),
                            None,
                            &html,
                            &mentions,
                            extras,
                            &[],
                        )
                        .await?;
                    self.cache_sent(id, &sent.message, &html, extras)
                };
                // AMS grants access to the upload by thread ID, before the message is posted.
                let chat = if let Some(error) = unknown {
                    self.recover_one_on_one(conversation_id, error).await?
                } else if !extras.images.is_empty()
                    && self.unconfirmed_chat(conversation_id)?
                    && let Some(chat) = self.ensure_one_on_one_for_send(conversation_id).await?
                {
                    chat
                } else {
                    match send(conversation_id).await {
                        Ok(record) => {
                            return Ok(SentMessage {
                                record,
                                kept_target_draft: false,
                            });
                        }
                        Err(error) => self.recover_one_on_one(conversation_id, error).await?,
                    }
                };
                return Ok(SentMessage {
                    record: send(&chat.conversation_id).await?,
                    kept_target_draft: chat.kept_target_draft,
                });
            }
            (Conversation::Chat, Some(root_id)) => {
                return self
                    .send_reply_via_chatsvc(
                        conversation_id,
                        root_id,
                        &html,
                        &mentions,
                        extras,
                        None,
                    )
                    .await;
            }
            // Graph has no way to send a reply to the channel as well; Teams' own service does.
            (Conversation::Channel { .. }, Some(root_id)) if extras.share_in_main => {
                // Teams web was not seen sending these to a channel; the quote path refuses
                // them for a channel too.
                if !extras.images.is_empty() || !extras.files.is_empty() {
                    return Err(Error::Unsupported(
                        "a picture or file in a channel reply for thread and channel",
                    ));
                }
                // Teams web writes the id the reply is sent with into `rclch`: send it with one
                // of ours when the caller has none.
                let client_message_id = (extras.client_message_id.clone())
                    .unwrap_or_else(chatsvc::new_client_message_id);
                let extras = MessageExtras {
                    client_message_id: Some(client_message_id.clone()),
                    ..extras.clone()
                };
                return self
                    .send_reply_via_chatsvc(
                        conversation_id,
                        root_id,
                        &html,
                        &mentions,
                        &extras,
                        Some(&client_message_id),
                    )
                    .await;
            }
            (Conversation::Channel { team_id }, Some(root_id)) => {
                self.remote
                    .reply_to_channel_message(
                        &team_id,
                        conversation_id,
                        root_id,
                        &html,
                        &mentions,
                        extras,
                    )
                    .await?
            }
            (Conversation::Channel { .. }, None) => {
                return Err(Error::Unsupported(
                    "a channel send without a thread root; use post_to_channel",
                ));
            }
        };
        // Only a reply in a thread of a channel that went through Graph gets here: the other
        // sends returned above. Only a Threads channel was seen writing these markers. Graph has
        // no client message id to give `rclch`. The markers are
        // written before the stored copy shows: the row of the reply that is still sending goes
        // when this returns, and a copy that is in the store by then would show twice.
        if let Some(root_id) = thread_root_id
            && self
                .store
                .channel_is_threaded(conversation_id)
                .unwrap_or(false)
            && let Some(record) = message_record(conversation_id, &sent)
        {
            self.mark_sent_reply_read(conversation_id, root_id, &record, None, false)
                .await;
        }
        let record = self.cache_sent(conversation_id, &sent, &html, extras)?;
        Ok(SentMessage {
            record,
            kept_target_draft: false,
        })
    }

    /// A reply in a thread of a chat, or of a channel when it goes to the channel as well.
    /// `channel_reply_id` is the id that a reply for thread and channel was sent with: its read
    /// markers are written before the stored copy shows (see the Graph reply).
    async fn send_reply_via_chatsvc(
        &self,
        conversation_id: &str,
        root_id: &str,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
        channel_reply_id: Option<&str>,
    ) -> Result<SentMessage> {
        let sent = self
            .send_via_chatsvc(
                &ConversationRef::channel_reply(conversation_id, root_id),
                Some(root_id),
                html,
                mentions,
                extras,
                &[],
            )
            .await?;
        if let Some(client_message_id) = channel_reply_id
            && let Some(record) = message_record(conversation_id, &sent.message)
        {
            self.mark_sent_reply_read(
                conversation_id,
                root_id,
                &record,
                Some(client_message_id),
                true,
            )
            .await;
        }
        let record = self.cache_sent(conversation_id, &sent.message, &sent.html, extras)?;
        Ok(SentMessage {
            record,
            kept_target_draft: false,
        })
    }

    pub(crate) fn unconfirmed_chat(&self, conversation_id: &str) -> Result<bool> {
        // A local draft has a creation timestamp too.
        Ok(self.store.sync_state(conversation_id)?.is_none()
            && self.store.message_count(conversation_id)? == 0
            && self
                .store
                .chat(conversation_id)?
                .is_none_or(|chat| !chat_confirmed_by_server(&chat)))
    }

    pub fn is_missing_unconfirmed_one_on_one(
        &self,
        chat: &ChatRecord,
        error: &Error,
    ) -> Result<bool> {
        Ok(!chat_confirmed_by_server(chat)
            && error.is_missing_thread()
            && crate::native::one_on_one_ids(&chat.id).is_some()
            && self.unconfirmed_chat(&chat.id)?)
    }

    fn is_missing_stored_unconfirmed_one_on_one(
        &self,
        chat_id: &str,
        error: &Error,
    ) -> Result<bool> {
        match self.store.chat(chat_id)? {
            Some(chat) => self.is_missing_unconfirmed_one_on_one(&chat, error),
            None => Ok(false),
        }
    }

    /// Recover a missing 1:1 only on send, scheduling or the outbox's pre-resend check.
    pub async fn recover_one_on_one(
        &self,
        conversation_id: &str,
        error: Error,
    ) -> Result<RecoveredChat> {
        if !error.is_missing_thread() && !matches!(error, Error::UnknownConversation(_)) {
            return Err(error);
        }
        self.ensure_one_on_one_for_send(conversation_id)
            .await?
            .ok_or(error)
    }

    pub(crate) async fn ensure_one_on_one_for_send(
        &self,
        conversation_id: &str,
    ) -> Result<Option<RecoveredChat>> {
        let my_user_id = self.my_user_id().await?;
        let Some(partner) = one_on_one_partner(conversation_id, &my_user_id) else {
            return Ok(None);
        };
        let created = self.remote.ensure_one_on_one(&my_user_id, &partner).await?;
        let target_id = created.id.clone();
        if self.store.chat(&target_id)?.is_none() {
            let mut record = self.partner_chat_record(&created, &my_user_id);
            if record.title.is_empty()
                && let Some(old) = self.store.chat(conversation_id)?
            {
                record.title = old.title;
            }
            self.store.upsert_chats(&[record])?;
        }
        let mut kept_target_draft = false;
        if target_id != conversation_id {
            kept_target_draft = self.store.rekey_chat(conversation_id, &target_id)?;
            let _ = self.events.send(crate::events::CoreEvent::ChatRekeyed {
                old_id: conversation_id.to_owned(),
                new_id: target_id.clone(),
                kept_target_draft,
            });
        } else {
            let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        }
        Ok(Some(RecoveredChat {
            conversation_id: target_id,
            kept_target_draft,
        }))
    }

    /// Quoted reply in Teams' chatsvc shape; channels answer in the thread of `message_id`.
    pub async fn reply_to(
        &self,
        conversation_id: &str,
        message_id: &str,
        markdown: &str,
    ) -> Result<MessageRecord> {
        self.reply_to_with_mentions(conversation_id, message_id, markdown, &[])
            .await
    }

    pub async fn reply_to_with_mentions(
        &self,
        conversation_id: &str,
        message_id: &str,
        markdown: &str,
        mentions: &[MentionInput],
    ) -> Result<MessageRecord> {
        self.reply_to_with_extras(
            conversation_id,
            message_id,
            &sent_html(markdown),
            mentions,
            &MessageExtras::default(),
        )
        .await
    }

    pub async fn reply_to_with_extras(
        &self,
        conversation_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[MentionInput],
        extras: &MessageExtras,
    ) -> Result<MessageRecord> {
        self.reply_in_thread_with_extras(
            conversation_id,
            &[message_id],
            None,
            html,
            mentions,
            extras,
        )
        .await
    }

    /// Quotes `message_ids` in this order. In a channel they all have to be in one thread.
    pub async fn reply_in_thread_with_extras(
        &self,
        conversation_id: &str,
        message_ids: &[&str],
        expected_root: Option<&str>,
        html: &str,
        mentions: &[MentionInput],
        extras: &MessageExtras,
    ) -> Result<MessageRecord> {
        let conversation = self.resolve(conversation_id).await?;
        let (html, mentions) = outgoing(&conversation, html, mentions)?;
        let ids: Vec<String> = message_ids.iter().map(|id| (*id).to_owned()).collect();
        let mut known = self.store.messages_by_id(conversation_id, &ids)?;
        let quoted: Vec<_> = ids.iter().map(|id| (id, known.remove(id))).collect();
        let (chatsvc_conversation, root_id) = match &conversation {
            // A chat with threads: the box says whether the answer goes into the thread.
            Conversation::Chat => match expected_root {
                Some(root_id) => (
                    ConversationRef::channel_reply(conversation_id, root_id),
                    Some(root_id.to_owned()),
                ),
                None => (ConversationRef::chat(conversation_id), None),
            },
            Conversation::Channel { .. } => {
                let mut roots = quoted.iter().map(|(id, record)| {
                    record
                        .as_ref()
                        .and_then(|record| record.reply_to_id.clone())
                        .unwrap_or_else(|| (*id).clone())
                });
                let root_id = roots
                    .next()
                    .ok_or(Error::Unsupported("a reply without a quoted message"))?;
                if roots.any(|other| other != root_id) {
                    return Err(Error::Unsupported("quotes from several threads"));
                }
                (
                    ConversationRef::channel_reply(conversation_id, &root_id),
                    Some(root_id),
                )
            }
        };
        // A restored quote must not redirect a send or an outbox retry to another post.
        if expected_root.is_some() && expected_root != root_id.as_deref() {
            return Err(Error::Unsupported("a quote outside the selected thread"));
        }
        let quoted: Vec<MessageRecord> =
            quoted.into_iter().filter_map(|(_, found)| found).collect();
        // A quoted reply moves the read markers of its thread like any other reply: in a Threads
        // channel, and for a reply that goes to the channel as well (which only a Threads channel
        // has).
        let marks_thread = matches!(conversation, Conversation::Channel { .. })
            && root_id.is_some()
            && (extras.share_in_main
                || self
                    .store
                    .channel_is_threaded(conversation_id)
                    .unwrap_or(false));
        // Teams web writes the id the reply is sent with into `rclch`.
        let client_message_id =
            (extras.client_message_id.clone()).unwrap_or_else(chatsvc::new_client_message_id);
        let extras_with_id = MessageExtras {
            client_message_id: Some(client_message_id.clone()),
            ..extras.clone()
        };
        if let Some((sent, html)) = self
            .quote_reply_via_chatsvc(
                &chatsvc_conversation,
                root_id.as_deref(),
                &quoted,
                &html,
                &mentions,
                if marks_thread {
                    &extras_with_id
                } else {
                    extras
                },
            )
            .await?
        {
            if marks_thread
                && let Some(root_id) = root_id.as_deref()
                && let Some(record) = message_record(conversation_id, &sent)
            {
                self.mark_sent_reply_read(
                    conversation_id,
                    root_id,
                    &record,
                    Some(&client_message_id),
                    extras.share_in_main,
                )
                .await;
            }
            return self.cache_sent(conversation_id, &sent, &html, extras);
        }
        // Graph has no flag for the channel: a reply for both is refused, never sent for the
        // thread alone.
        if extras.share_in_main && matches!(conversation, Conversation::Channel { .. }) {
            return Err(Error::Unsupported(
                "a quoted reply for thread and channel with a picture, a file or a team or tag mention",
            ));
        }
        let sent = match (&conversation, &root_id) {
            (Conversation::Channel { team_id }, Some(root_id)) => {
                self.remote
                    .reply_to_channel_message(
                        team_id,
                        conversation_id,
                        root_id,
                        &html,
                        &mentions,
                        extras,
                    )
                    .await?
            }
            _ => {
                self.send_via_chatsvc(
                    &chatsvc_conversation,
                    root_id.as_deref(),
                    &html,
                    &mentions,
                    extras,
                    &[],
                )
                .await?
                .message
            }
        };
        // Through Graph: no client message id for `rclch`, and never for the channel.
        if marks_thread
            && let Some(root_id) = root_id.as_deref()
            && let Some(record) = message_record(conversation_id, &sent)
        {
            self.mark_sent_reply_read(conversation_id, root_id, &record, None, false)
                .await;
        }
        self.cache_sent(conversation_id, &sent, &html, extras)
    }

    /// Own and not deleted. Chat messages, channel posts and channel replies alike.
    pub fn can_edit(&self, record: &MessageRecord) -> bool {
        crate::stored::can_edit(record, &self.my_stored_id())
    }

    pub fn can_delete(&self, record: &MessageRecord) -> bool {
        self.is_own(record)
    }

    fn is_own(&self, record: &MessageRecord) -> bool {
        crate::stored::can_delete(record, &self.my_stored_id())
    }

    fn my_stored_id(&self) -> String {
        let stored = self.store.meta(META_USER_ID);
        stored.ok().flatten().unwrap_or_default()
    }

    pub async fn post_to_channel(
        &self,
        channel_id: &str,
        markdown: &str,
        subject: Option<&str>,
    ) -> Result<MessageRecord> {
        self.post_to_channel_with_mentions(channel_id, markdown, subject, &[])
            .await
    }

    pub async fn post_to_channel_with_mentions(
        &self,
        channel_id: &str,
        markdown: &str,
        subject: Option<&str>,
        mentions: &[MentionInput],
    ) -> Result<MessageRecord> {
        self.post_to_channel_with_extras(
            channel_id,
            &sent_html(markdown),
            subject,
            mentions,
            &MessageExtras::default(),
        )
        .await
    }

    pub async fn post_to_channel_with_extras(
        &self,
        channel_id: &str,
        html: &str,
        subject: Option<&str>,
        mentions: &[MentionInput],
        extras: &MessageExtras,
    ) -> Result<MessageRecord> {
        let conversation = self.resolve(channel_id).await?;
        let Conversation::Channel { team_id } = &conversation else {
            return Err(Error::Unsupported("posting a root message to a chat"));
        };
        let sent = self
            .send_post((team_id, channel_id), html, subject, mentions, extras, None)
            .await?;
        self.cache_sent(channel_id, &sent.message, &sent.html, extras)
    }

    /// Upload then share; the app uses the two steps apart so a failed share does not upload again.
    pub async fn upload_attachment(
        &self,
        conversation_id: &str,
        file_name: &str,
        bytes: &[u8],
        progress: impl Fn(u8) + Send + Sync,
    ) -> Result<FileReference> {
        let uploaded = self
            .upload_attachment_file(conversation_id, file_name, bytes, progress)
            .await?;
        let link = self.share_attachment(conversation_id, &uploaded).await?;
        let mut reference = uploaded.reference().ok_or_else(missing_attachment_id)?;
        if let Some(link) = link.filter(|link| !link.is_empty()) {
            reference.content_url = link;
        }
        Ok(reference)
    }

    /// Chat files go to the sender's "Microsoft Teams Chat Files", channel files to the channel's folder.
    pub async fn upload_attachment_file(
        &self,
        conversation_id: &str,
        file_name: &str,
        bytes: &[u8],
        progress: impl Fn(u8) + Send + Sync,
    ) -> Result<UploadedFile> {
        let destination = match self.resolve(conversation_id).await? {
            Conversation::Chat => UploadDestination::ChatFiles,
            Conversation::Channel { team_id } => {
                UploadDestination::Folder(self.channel_folder(&team_id, conversation_id).await?)
            }
        };
        let uploaded = self
            .remote
            .upload_file(&destination, file_name, bytes, &progress)
            .await?;
        if uploaded.reference().is_none() {
            let _ = self.discard_attachment(&uploaded).await;
            return Err(missing_attachment_id());
        }
        Ok(uploaded)
    }

    /// Read-only for the other chat members; channels need nothing.
    /// `Some` is a sharing link that the chat message should carry instead of the item URL.
    pub async fn share_attachment(
        &self,
        conversation_id: &str,
        uploaded: &UploadedFile,
    ) -> Result<Option<String>> {
        self.share_with_chat(conversation_id, uploaded, ShareRole::Read)
            .await
    }

    /// `Some` as in [`Self::share_attachment`].
    pub async fn share_with_chat(
        &self,
        conversation_id: &str,
        uploaded: &UploadedFile,
        role: ShareRole,
    ) -> Result<Option<String>> {
        if !matches!(self.resolve(conversation_id).await?, Conversation::Chat) {
            return Ok(None);
        }
        let other_members = self.other_member_ids(conversation_id).await?;
        let recipients = if uploaded.home_drive {
            let emails = self.member_emails(conversation_id, &other_members).await?;
            // Bots and members Graph lists without an email cannot be invited in the home
            // tenant. Sending then would post a file nobody can open, with no notice.
            if emails.is_empty() && !other_members.is_empty() {
                return Err(graph::Error::SharingDenied(
                    "no chat member has an email the home tenant can invite".into(),
                )
                .into());
            }
            emails
        } else {
            other_members.into_iter().map(Recipient::ObjectId).collect()
        };
        self.remote.share_file(uploaded, &recipients, role).await
    }

    /// Whether the people of a chat can open a SharePoint link. `None` where Teams does not check:
    /// a channel, a link elsewhere, more than thirty people.
    pub async fn link_access(
        &self,
        conversation_id: &str,
        url: &str,
    ) -> Result<Option<LinkAccess>> {
        if !matches!(self.resolve(conversation_id).await?, Conversation::Chat) {
            return Ok(None);
        }
        let others = self.other_member_ids(conversation_id).await?;
        if others.is_empty() || others.len() > MAX_LINK_CHECK_PEOPLE {
            return Ok(None);
        }
        let group = others.len() > 1;
        let others: Vec<_> = others.into_iter().map(Recipient::ObjectId).collect();
        let access = self.remote.link_access(url, &others).await?;
        Ok(access.map(|access| LinkAccess {
            later_people_lack: access.later_people_lack && group,
            ..access
        }))
    }

    /// Lets the people of a chat open the file behind a SharePoint link.
    pub async fn grant_link_access(
        &self,
        conversation_id: &str,
        url: &str,
        role: ShareRole,
    ) -> Result<()> {
        let file = self
            .remote
            .cloud_file_reference(&graph::CloudFile {
                name: String::new(),
                size: 0,
                web_url: url.to_owned(),
                drive_id: None,
                item_id: None,
                last_opened: None,
            })
            .await?;
        self.share_with_chat(conversation_id, &file, role).await?;
        let others: Vec<_> = self
            .other_member_ids(conversation_id)
            .await?
            .into_iter()
            .map(Recipient::ObjectId)
            .collect();
        self.remote.grant_link(url, &others, role).await
    }

    /// The home tenant does not know the guest org's user ids, so a file there is shared by email.
    /// Members without an email, such as bots, cannot be invited and are left out.
    async fn member_emails(&self, chat_id: &str, user_ids: &[String]) -> Result<Vec<Recipient>> {
        let members = self.remote.chat_members(chat_id).await?;
        Ok(members
            .into_iter()
            .filter(|member| {
                member
                    .user_id
                    .as_ref()
                    .is_some_and(|user_id| user_ids.contains(user_id))
            })
            .filter_map(|member| member.email.map(Recipient::Email))
            .collect())
    }

    pub async fn discard_attachment(&self, uploaded: &UploadedFile) -> Result<()> {
        let owner = if uploaded.home_drive {
            self.home_engine
                .as_deref()
                .ok_or(Error::Unsupported("missing home drive"))?
        } else {
            self
        };
        let file = store::DiscardedUpload {
            drive_id: uploaded.drive_id.clone(),
            item_id: uploaded.item_id.clone(),
            etag: uploaded.etag.clone(),
        };
        // A malformed upload without a version can only be cleaned up immediately.
        if matches!(file.etag.trim(), "" | "*") {
            return owner.remote.delete_file(&file).await;
        }
        // Save before the first await so closing the app during another request cannot lose it.
        if let Err(error) = owner.store.queue_discard(&file) {
            self.report(format!("Could not save an attachment discard: {error}"));
            return owner.remote.delete_file(&file).await;
        }
        let _guard = owner.discard_lock.lock().await;
        owner.delete_discarded_upload(&file).await
    }

    pub async fn discard_agent_upload(&self, upload: store::StagedUpload) -> Result<()> {
        let _guard = self.discard_lock.lock().await;
        if let Some(file) = self.store.abandon_agent_upload(upload)? {
            self.delete_discarded_upload(&file).await?;
        }
        Ok(())
    }

    async fn delete_discarded_upload(&self, file: &store::DiscardedUpload) -> Result<()> {
        // The cloud picker may have reclaimed this version while we waited.
        if !self.store.discard_pending(file)? {
            return Ok(());
        }
        // A lost response can leave the file already gone (404). A changed file (412)
        // no longer belongs to the discarded draft.
        match self.remote.delete_file(file).await {
            Ok(()) => {}
            Err(error) if matches!(error_status(&error), Some(404 | 412)) => {}
            Err(error) => return Err(error),
        }
        Ok(self
            .store
            .finish_discard(&file.drive_id, &file.item_id, &file.etag)?)
    }

    pub async fn retry_discarded_attachments(&self) -> Result<()> {
        for file in self.store.pending_discards()? {
            let Ok(_guard) = self.discard_lock.try_lock() else {
                break;
            };
            if let Err(error) = self.delete_discarded_upload(&file).await
                && matches!(error_status(&error), None | Some(0 | 429 | 503))
            {
                // Stop on connection loss or throttling. One refused file must not block others.
                return Err(error);
            }
        }
        Ok(())
    }

    async fn channel_folder(&self, team_id: &str, channel_id: &str) -> Result<graph::DriveFolder> {
        let cached = self
            .channel_folders
            .lock()
            .expect("channel folder cache poisoned")
            .get(channel_id)
            .cloned();
        if let Some(folder) = cached {
            return Ok(folder);
        }
        let folder = self
            .remote
            .channel_files_folder(team_id, channel_id)
            .await?;
        self.channel_folders
            .lock()
            .expect("channel folder cache poisoned")
            .insert(channel_id.to_owned(), folder.clone());
        Ok(folder)
    }

    async fn other_member_ids(&self, chat_id: &str) -> Result<Vec<String>> {
        if chat_id == NOTES_CHAT_ID {
            return Ok(Vec::new());
        }
        let my_user_id = self.my_user_id().await?;
        let members = self
            .store
            .chat(chat_id)?
            .map(|chat| chat.members)
            .filter(|members| !members.is_empty())
            .ok_or_else(|| graph::Error::Upload("Chat members not loaded yet.".into()))?;
        Ok(members
            .into_iter()
            .filter_map(|member| member.user_id)
            .filter(|user_id| *user_id != my_user_id)
            .collect())
    }

    pub async fn refresh_message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<MessageRecord>> {
        let fetched = match self.resolve(conversation_id).await? {
            Conversation::Chat => self.remote.chat_message(conversation_id, message_id).await,
            Conversation::Channel { team_id } => {
                self.fetch_channel_message(&team_id, conversation_id, message_id)
                    .await
            }
        };
        let message = match fetched {
            Ok(message) => message,
            Err(error) => {
                self.report(format!("cannot refresh a message: {error}"));
                return Err(error);
            }
        };
        let Some(record) = message_record(conversation_id, &message) else {
            return Ok(None);
        };
        let mut record = record;
        self.apply_chat_emotions(conversation_id, std::slice::from_mut(&mut record))
            .await;
        let delta = self.ingest(conversation_id, vec![record.clone()])?;
        self.announce_stored_late(conversation_id, &delta);
        let links_changed = self.attach_links(conversation_id, &mut [&mut record]).await;
        self.announce(conversation_id, !delta.is_empty() || links_changed);
        self.name_records(conversation_id, std::slice::from_mut(&mut record))
            .await?;
        Ok(Some(record))
    }

    /// Loads those of the messages that are not stored here. Fails when one cannot be had.
    pub async fn load_missing_messages(
        &self,
        conversation_id: &str,
        message_ids: &[String],
    ) -> Result<()> {
        let known = self.store.messages_by_id(conversation_id, message_ids)?;
        for id in message_ids.iter().filter(|id| !known.contains_key(*id)) {
            self.refresh_message(conversation_id, id)
                .await?
                .ok_or_else(|| Error::UnknownConversation(id.clone()))?;
        }
        Ok(())
    }

    pub async fn open_post(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<OpenedPost>> {
        let Conversation::Channel { team_id } = self.resolve(conversation_id).await? else {
            return Err(Error::Unsupported("opening a post of a chat"));
        };
        let root_ids = [message_id.to_owned()];
        let (fetched, replies) = tokio::join!(
            self.fetch_channel_message(&team_id, conversation_id, message_id),
            self.remote
                .channel_replies(&team_id, conversation_id, &root_ids)
        );
        let message = match fetched {
            Ok(message) => message,
            Err(error) => {
                self.report(format!("cannot open a post: {error}"));
                return Err(error);
            }
        };
        let Some(record) = message_record(conversation_id, &message) else {
            return Ok(None);
        };
        let replies_loaded = record.reply_to_id.is_none()
            && replies
                .as_ref()
                .is_ok_and(|listings| listings.iter().all(Result::is_ok));
        let mut records = vec![record];
        if replies_loaded {
            records.extend(
                replies
                    .into_iter()
                    .flatten()
                    .flatten()
                    .flatten()
                    .filter_map(|reply| message_record(conversation_id, &reply)),
            );
        }
        self.apply_chat_emotions(conversation_id, &mut records)
            .await;
        let mut record = records[0].clone();
        let delta = self.ingest(conversation_id, records)?;
        self.announce_stored_late(conversation_id, &delta);
        let links_changed = self.attach_links(conversation_id, &mut [&mut record]).await;
        self.announce(conversation_id, !delta.is_empty() || links_changed);
        self.name_records(conversation_id, std::slice::from_mut(&mut record))
            .await?;
        Ok(Some(OpenedPost {
            record,
            replies_loaded,
        }))
    }

    pub async fn attach_link_preview(
        &self,
        conversation_id: &str,
        message_id: &str,
        preview: &LinkPreview,
    ) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        let links_json = preview.links_json();
        if self
            .store
            .set_message_links(conversation_id, message_id, &links_json)?
        {
            self.announce(conversation_id, true);
        }
        self.remote.set_message_links(&target, &links_json).await
    }

    pub async fn mark_read(&self, conversation_id: &str) -> Result<()> {
        if let Conversation::Channel { .. } = self.resolve(conversation_id).await? {
            return self.mark_channel_read(conversation_id).await;
        }
        let _turn = self.turn_to_mark(conversation_id).await;
        let now = Utc::now();
        let last_message_at = self.store.newest_listed_at(conversation_id)?.unwrap_or(now);
        self.remote
            .set_read_horizon(
                conversation_id,
                &read_horizon::read_up_to(last_message_at, now),
            )
            .await?;
        // Always: another device can have marked the chat as unread since the last listing.
        self.set_read_bookmark(conversation_id, &read_horizon::cleared_bookmark(now))
            .await?;
        self.confirmed_reads.lock().unwrap().confirm(
            conversation_id,
            last_message_at,
            now,
            std::time::Instant::now(),
        );
        self.store
            .mark_chat_read(conversation_id, last_message_at)?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    async fn mark_channel_read(&self, channel_id: &str) -> Result<()> {
        let now = Utc::now();
        let listed_at = self
            .store
            .channel(channel_id)?
            .and_then(|channel| channel.last_message_at);
        // A live post is stored, and its notification shown, before the next listing moves the
        // channel's time.
        let last_message_at = listed_at
            .max(self.store.newest_message_at(channel_id)?)
            .unwrap_or(now);
        let started = std::time::Instant::now();
        self.remote
            .set_read_horizon(channel_id, &read_horizon::read_up_to(last_message_at, now))
            .await?;
        let accepted = std::time::Instant::now();
        let ahead = listed_at.map_or("no listed time".to_owned(), |listed_at| {
            let ahead_ms = (last_message_at - listed_at).num_milliseconds();
            format!("{ahead_ms} ms ahead of the channel list")
        });
        log::info!(
            "channel read mark accepted in {} ms, {ahead}",
            accepted.duration_since(started).as_millis()
        );
        // Always, as for a chat: a root post marked unread in Teams keeps the channel unread
        // until its bookmark is cleared, and another device can have set it since the last
        // listing. The read itself is done, so a failure is only logged.
        if let Err(error) = self
            .remote
            .set_read_bookmark(channel_id, &read_horizon::cleared_bookmark(now))
            .await
        {
            log::warn!("the unread bookmark of a channel was not cleared: {error}");
        }
        {
            // Held until the store has it: a refresh with older states must not write in between.
            let mut confirmed = self.confirmed_channel_reads.lock().unwrap();
            confirmed.confirm(channel_id, last_message_at, now, accepted);
            self.store.mark_channel_read(channel_id)?;
            self.store.clear_channel_mentions(channel_id)?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn mark_all_channels_read(&self) -> Result<()> {
        let now_ms = Utc::now().timestamp_millis();
        let _guard = self.mark_all_channels_lock.lock().await;
        let horizon = self.remote.mark_all_channels_read(now_ms).await?;
        {
            let mut known = self.app_channel_horizon_ms.lock().unwrap();
            *known = (*known).max(horizon.channel_ms);
            self.store.mark_channels_read_through(*known)?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        self.refresh_marked_channel_mentions().await;
        Ok(())
    }

    pub async fn mark_unread(&self, chat_id: &str) -> Result<()> {
        let last_message_at = self
            .store
            .chat(chat_id)?
            .and_then(|chat| chat.last_message_at)
            .ok_or(Error::Unsupported(
                "marking a chat without messages as unread",
            ))?;
        self.mark_unread_from(chat_id, last_message_at).await
    }

    pub async fn mark_unread_from(
        &self,
        chat_id: &str,
        message_created_at: DateTime<Utc>,
    ) -> Result<()> {
        let _turn = self.turn_to_mark(chat_id).await;
        let now = Utc::now();
        let last_read_at = message_created_at - Duration::milliseconds(1);
        let bookmark = read_horizon::bookmark_at(
            message_created_at,
            &self.message_id_at(chat_id, message_created_at)?,
            now,
        );
        self.set_read_bookmark(chat_id, &bookmark).await?;
        self.confirmed_reads.lock().unwrap().confirm_unread(
            chat_id,
            last_read_at,
            now,
            std::time::Instant::now(),
        );
        self.store.mark_chat_unread(chat_id, last_read_at)?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Reading a chat and marking it as unread wait for each other, so the last one stays.
    async fn turn_to_mark(&self, chat_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut turns = self.mark_turns.lock().unwrap();
            turns.entry(chat_id.to_owned()).or_default().clone()
        };
        turn.lock_owned().await
    }

    async fn set_read_bookmark(&self, chat_id: &str, bookmark: &str) -> Result<()> {
        self.remote.set_read_bookmark(chat_id, bookmark).await?;
        // A read of the recent chats need not list this one again.
        if let Some(state) = self.chat_states.lock().unwrap().get_mut(chat_id) {
            state.read.set_bookmark(bookmark);
        }
        Ok(())
    }

    fn message_id_at(&self, chat_id: &str, created_at: DateTime<Utc>) -> Result<String> {
        Ok(self
            .store
            .messages_between(chat_id, created_at, created_at)?
            .into_iter()
            .next()
            .map(|message| message.message_id)
            .unwrap_or_else(|| created_at.timestamp_millis().to_string()))
    }

    pub async fn set_chat_muted(&self, chat_id: &str, muted: bool) -> Result<()> {
        self.remote.set_chat_muted(chat_id, muted).await?;
        // A listing that is under way or cannot read the states takes them from here.
        if let Some(state) = self.chat_states.lock().unwrap().get_mut(chat_id) {
            state.muted = muted;
            state.alerts_chosen = true;
        }
        self.store.confirm_chat_muted(chat_id, muted)?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: store::ChannelNotifications,
    ) -> Result<()> {
        let _write = self.layout_writes.begin();
        self.remote
            .set_channel_notifications(channel_id, notifications)
            .await?;
        let _guard = self.folder_write_lock.lock().await;
        self.store
            .set_channel_notifications(channel_id, notifications)?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn hide_chat(&self, chat_id: &str) -> Result<()> {
        match self
            .remote
            .set_chat_hidden_at(chat_id, Some(Utc::now().timestamp_millis()))
            .await
        {
            Ok(()) if is_notes_chat(chat_id) => {
                // The recent chats need not list it again, and the known state would bring it back.
                let mut known = self.chat_states.lock().unwrap();
                if let Some(state) = known.get_mut(chat_id) {
                    state.hidden = Some(true);
                    state.hidden_at_ms = Some(Utc::now().timestamp_millis());
                }
            }
            Ok(()) => {
                let hidden_after = self
                    .store
                    .newest_listed_at(chat_id)?
                    .unwrap_or_else(Utc::now);
                self.with_locally_hidden(|locally| locally.hide(chat_id, hidden_after))?;
            }
            Err(error) if self.is_missing_stored_unconfirmed_one_on_one(chat_id, &error)? => {}
            Err(error) => return Err(error),
        }
        self.store.remove_chats(&[chat_id.to_owned()])?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn unhide_chat(&self, chat_id: &str) -> Result<()> {
        if is_notes_chat(chat_id) {
            self.remote.set_chat_hidden_at(chat_id, None).await?;
            self.refresh_sidebar_full().await?;
            return Ok(());
        }
        self.remote.set_chat_hidden_at(chat_id, None).await?;
        let now = Utc::now();
        self.with_locally_hidden(|locally| locally.unhide(chat_id, now))?;
        self.refresh_sidebar_full().await?;
        Ok(())
    }

    /// Teams' "Remove chat history": the chat stays hidden until a message newer than the last one.
    pub async fn remove_chat_history(&self, chat_id: &str) -> Result<()> {
        let last_message_at = self.store.newest_known_at(chat_id)?;
        self.remove_chat_history_until(chat_id, last_message_at)
            .await
    }

    /// `last_message_at`: from before the caller took the chat off the list (`newest_known_at`).
    pub async fn remove_chat_history_until(
        &self,
        chat_id: &str,
        last_message_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let cleared_until_ms = cleared_until_ms(last_message_at, Utc::now());
        match self
            .remote
            .clear_chat_history(chat_id, cleared_until_ms)
            .await
        {
            Ok(()) => {
                self.with_locally_hidden(|locally| {
                    locally.hide(chat_id, last_message_at.unwrap_or_else(Utc::now))
                })?;
                self.clear_histories(&[(chat_id.to_owned(), cleared_until_ms)])?;
            }
            Err(error) if self.is_missing_stored_unconfirmed_one_on_one(chat_id, &error)? => {}
            Err(error) => return Err(error),
        }
        self.store.remove_chats(&[chat_id.to_owned()])?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn rename_chat(&self, chat_id: &str, topic: &str) -> Result<()> {
        self.remote.set_chat_topic(chat_id, topic).await?;
        if let Some(mut chat) = self.store.chat(chat_id)? {
            chat.title = topic.to_owned();
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        self.load_change_line(chat_id).await;
        Ok(())
    }

    /// Teams' "Change picture" for a group chat: the picture made by `prepare_group_picture` is set on the
    /// chat, which then shows it without fetching it back.
    pub async fn set_chat_picture(&self, chat_id: &str, picture: GroupPicture) -> Result<()> {
        let picture_url = self.remote.set_chat_picture(chat_id, &picture.jpeg).await?;
        if let Ok(mut set) = self.set_pictures.lock() {
            set.insert(
                chat_id.to_owned(),
                (picture_url.clone(), std::time::Instant::now()),
            );
        }
        self.cache_picture(chat_picture_key(&picture_url), picture.jpeg)?;
        if let Some(mut chat) = self.store.chat(chat_id)? {
            chat.picture_url = Some(picture_url);
            chat.picture_known = true;
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Teams' "Remove picture" for a group chat: the picture is deleted and the chat shows
    /// the default avatar again.
    pub async fn remove_chat_picture(&self, chat_id: &str) -> Result<()> {
        self.remote.remove_chat_picture(chat_id).await?;
        if let Ok(mut set) = self.set_pictures.lock() {
            // An empty url marks a removal, so a listing from before it cannot bring the
            // picture back within the grace period.
            set.insert(
                chat_id.to_owned(),
                (String::new(), std::time::Instant::now()),
            );
        }
        if let Some(mut chat) = self.store.chat(chat_id)? {
            chat.picture_url = None;
            chat.picture_known = true;
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Accepts a chat request. `person_id` is the other person of a 1:1 chat, `None` in a group.
    pub async fn accept_chat(&self, chat_id: &str, person_id: Option<&str>) -> Result<()> {
        match person_id {
            Some(person_id) => self.remote.accept_chat_person(person_id).await?,
            None => {
                let own_user_id = self.my_user_id().await?;
                self.remote.accept_group_chat(chat_id, &own_user_id).await?;
            }
        }
        if let Some(mut chat) = self.store.chat(chat_id)? {
            chat.request = Some(false);
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Blocks the person of a chat request; the chat leaves the list, as in Teams.
    pub async fn block_chat_person(&self, chat_id: &str, person_id: &str) -> Result<()> {
        self.remote.set_person_blocked(person_id, true).await?;
        self.hide_chat(chat_id).await
    }

    pub async fn block_person(&self, user_id: &str) -> Result<()> {
        self.remote.set_person_blocked(user_id, true).await
    }

    pub async fn unblock_person(&self, user_id: &str) -> Result<()> {
        self.remote.set_person_blocked(user_id, false).await
    }

    pub async fn blocked_people(&self) -> Result<Vec<String>> {
        self.remote.blocked_people().await
    }

    pub async fn leave_chat(&self, chat_id: &str) -> Result<()> {
        let user_id = self.my_user_id().await?;
        self.remote.remove_chat_member(chat_id, &user_id).await?;
        // Teams still lists a left chat. Hidden here in any case; on the account when it lets a
        // former member do that.
        if let Err(error) = self
            .remote
            .set_chat_hidden_at(chat_id, Some(Utc::now().timestamp_millis()))
            .await
        {
            self.report(format!("a left chat stays listed in Teams: {error}"));
        }
        let hidden_after = self
            .store
            .newest_listed_at(chat_id)?
            .unwrap_or_else(Utc::now);
        self.with_locally_hidden(|locally| locally.hide(chat_id, hidden_after))?;
        self.store.remove_chats(&[chat_id.to_owned()])?;
        self.store.forget_history(chat_id)?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(())
    }

    /// The id of the chat message posted with `client_message_id`, also in a thread of the chat.
    pub async fn find_posted(
        &self,
        chat_id: &str,
        thread_root_id: Option<&str>,
        client_message_id: &str,
    ) -> Result<Option<String>> {
        let found = (self.remote.find_posted(chat_id, client_message_id)).await?;
        match thread_root_id {
            Some(root_id) if found.is_none() => {
                let thread = ConversationRef::channel_reply(chat_id, root_id).conversation_id();
                self.remote.find_posted(&thread, client_message_id).await
            }
            _ => Ok(found),
        }
    }

    pub async fn remove_chat_member(&self, chat_id: &str, user_id: &str) -> Result<()> {
        self.remote.remove_chat_member(chat_id, user_id).await?;
        self.receipts.member_changes.note(chat_id);
        if let Some(native) = self.remote.native_cache() {
            native.forget_roster_member(&self.store, chat_id, user_id);
        }
        if let Some(mut chat) = self.store.chat(chat_id)? {
            chat.members
                .retain(|member| member.user_id.as_deref() != Some(user_id));
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        self.refresh_receipts_for_new_members(chat_id).await;
        self.load_change_line(chat_id).await;
        Ok(())
    }

    /// Removing an agent removes its app from the chat (see `CardActions::remove_bot_app`);
    /// the bot then leaves the roster like a removed person.
    pub async fn remove_chat_agent(&self, chat_id: &str, bot_id: &str) -> Result<()> {
        self.remote.remove_chat_agent(chat_id, bot_id).await?;
        self.bot_left(chat_id, bot_id)?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        self.load_change_line(chat_id).await;
        Ok(())
    }

    /// Its bots leave the roster with it.
    pub async fn remove_app_from_chat(&self, chat_id: &str, app: &ChatApp) -> Result<()> {
        self.remote.remove_app(chat_id, &app.app_id).await?;
        for bot_id in &app.bot_ids {
            let bot_id = format!("28:{}", bot_guid(bot_id));
            self.bot_left(chat_id, &bot_id)?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        self.load_change_line(chat_id).await;
        Ok(())
    }

    fn bot_left(&self, chat_id: &str, bot_id: &str) -> Result<()> {
        self.receipts.member_changes.note(chat_id);
        self.forget_chat_app(chat_id, bot_id);
        if let Some(native) = self.remote.native_cache() {
            native.forget_roster_member(&self.store, chat_id, bot_id);
        }
        if let Some(mut chat) = self.store.chat(chat_id)? {
            chat.bots
                .retain(|bot| bot.user_id.as_deref() != Some(bot_id));
            chat.members
                .retain(|member| member.user_id.as_deref() != Some(bot_id));
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        Ok(())
    }

    /// The line about a new member or name is a message of the service. The live event for it can
    /// be missed, so it is read right away; the change itself is done either way.
    async fn load_change_line(&self, chat_id: &str) {
        if let Err(error) = self.fetch_newer(chat_id).await {
            self.report(format!("cannot read the line of a chat change: {error}"));
        }
    }

    pub async fn add_chat_members(
        &self,
        chat_id: &str,
        people: &[store::MemberRecord],
        share: chatsvc::HistoryShare,
    ) -> Result<()> {
        let user_ids: Vec<String> = people
            .iter()
            .filter_map(|person| person.user_id.clone())
            .collect();
        self.remote
            .add_chat_members(chat_id, &user_ids, share)
            .await?;
        self.receipts.member_changes.note(chat_id);
        if let Some(mut chat) = self.store.chat(chat_id)? {
            crate::roster_event::merge_members(&mut chat.members, people);
            self.store.upsert_chats(std::slice::from_ref(&chat))?;
        }
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        self.refresh_receipts_for_new_members(chat_id).await;
        self.load_change_line(chat_id).await;
        Ok(())
    }

    pub async fn send_typing(
        &self,
        conversation_id: &str,
        thread_root_id: Option<&str>,
    ) -> Result<()> {
        let conversation = match (self.resolve(conversation_id).await?, thread_root_id) {
            (Conversation::Chat, _) => ConversationRef::chat(conversation_id),
            (Conversation::Channel { .. }, None) => ConversationRef::channel_root(conversation_id),
            (Conversation::Channel { .. }, Some(root_id)) => {
                ConversationRef::channel_reply(conversation_id, root_id)
            }
        };
        self.remote.send_typing(&conversation).await
    }

    pub async fn ack_urgent_message(&self, chat_id: &str, message_id: &str) -> Result<()> {
        self.remote.ack_urgent_message(chat_id, message_id).await
    }

    pub async fn set_reaction(
        &self,
        conversation_id: &str,
        message_id: &str,
        reaction_type: &str,
    ) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        self.remote.set_reaction(&target, reaction_type).await?;
        self.refresh_message(conversation_id, message_id).await?;
        Ok(())
    }

    pub async fn unset_reaction(
        &self,
        conversation_id: &str,
        message_id: &str,
        reaction_type: &str,
    ) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        self.remote.unset_reaction(&target, reaction_type).await?;
        self.refresh_message(conversation_id, message_id).await?;
        Ok(())
    }

    pub async fn edit_message(
        &self,
        conversation_id: &str,
        message_id: &str,
        markdown: &str,
    ) -> Result<()> {
        self.edit_message_with_mentions(conversation_id, message_id, markdown, &[])
            .await
    }

    pub async fn edit_message_with_mentions(
        &self,
        conversation_id: &str,
        message_id: &str,
        markdown: &str,
        mentions: &[MentionInput],
    ) -> Result<()> {
        self.edit_message_html(conversation_id, message_id, &sent_html(markdown), mentions)
            .await
    }

    pub async fn edit_message_html(
        &self,
        conversation_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[MentionInput],
    ) -> Result<()> {
        self.edit_post_html(conversation_id, message_id, html, mentions, None)
            .await
    }

    /// `subject` replaces the subject of a channel post, an empty one removes it; `None` keeps it.
    pub async fn edit_post_html(
        &self,
        conversation_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[MentionInput],
        subject: Option<&str>,
    ) -> Result<()> {
        let none = MessageExtras::default();
        self.edit_post_with(conversation_id, message_id, html, mentions, subject, &none)
            .await
    }

    /// `added`: pictures and files that join those of the message, the pictures `html` places
    /// itself, and a new importance.
    pub async fn edit_post_with(
        &self,
        conversation_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[MentionInput],
        subject: Option<&str>,
        added: &MessageExtras,
    ) -> Result<()> {
        let clear_subject = self
            .write_edited_post(conversation_id, message_id, html, mentions, subject, added)
            .await?;
        self.refresh_edited_post(conversation_id, message_id, clear_subject)
            .await
    }

    /// Reports whether Teams saved the edit. A later sync can repair a failed cache refresh.
    pub async fn edit_post_confirmed(
        &self,
        conversation_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[MentionInput],
        subject: Option<&str>,
    ) -> Result<()> {
        let none = MessageExtras::default();
        let clear_subject = self
            .write_edited_post(conversation_id, message_id, html, mentions, subject, &none)
            .await?;
        let _ = self
            .refresh_edited_post(conversation_id, message_id, clear_subject)
            .await;
        Ok(())
    }

    async fn write_edited_post(
        &self,
        conversation_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[MentionInput],
        subject: Option<&str>,
        added: &MessageExtras,
    ) -> Result<bool> {
        let conversation = self.resolve(conversation_id).await?;
        let (mut html, mentions) = match conversation {
            Conversation::Chat => {
                let mentions = self.with_bot_app_ids(conversation_id, mentions).await;
                outgoing(&conversation, html, &mentions)?
            }
            Conversation::Channel { .. } => {
                outgoing(&conversation, html, &self.with_chatsvc_ids(mentions)?)?
            }
        };
        let target = self.message_target(conversation_id, message_id)?;
        if !added.images.is_empty() {
            let uploaded = self.upload_images(conversation_id, &added.images).await?;
            html = with_ams_images(&html, &uploaded);
        }
        let mut extras = MessageExtras {
            importance: added.importance,
            removed_files: added.removed_files.clone(),
            ..MessageExtras::default()
        };
        let mut stored_subject = None;
        if let Some(record) = self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])?
            .remove(message_id)
        {
            let mut preserved = crate::stored::edit_preserved(&record);
            preserved.remove_pictures(&added.placed_pictures);
            // A channel post with a team or tag mention is edited through Graph, which knows its
            // own links. Teams' chat service does not, so a picture read through Graph goes back
            // as the Teams image behind its link.
            let via_graph = matches!(target, MessageTarget::Channel { .. })
                && mention_entries(&mentions).is_none();
            if !via_graph {
                html = crate::chat_send::graph_pictures_as_ams(&html);
                for media in &mut preserved.media {
                    media.html = crate::chat_send::graph_picture_as_ams(&media.html);
                }
            }
            html = format!("{}{}", preserved.quote_html, preserved.with_media(&html));
            preserved.remove_files(&added.removed_files);
            extras.files = preserved.files;
            extras.kept = preserved.kept;
            stored_subject = record.subject;
        }
        extras.new_file_count = added.files.len();
        // The cached copy can have them already.
        (extras.files).retain(|file| {
            !(added.files.iter()).any(|new| new.attachment_id == file.attachment_id)
        });
        extras.files.extend_from_slice(&added.files);
        let subject = edited_subject(subject, stored_subject);
        // Graph would change the post in this channel alone.
        if mention_entries(&mentions).is_none()
            && self.cross_post_id(conversation_id, message_id)?.is_some()
        {
            return Err(Error::Unsupported(
                "editing in a team or tag mention in several channels",
            ));
        }
        let failed = self
            .remote
            .edit_message(&target, &html, &mentions, &extras, subject.as_deref())
            .await?;
        self.keep_edit_outcome(conversation_id, message_id, failed)?;
        Ok(subject.as_deref() == Some(""))
    }

    async fn refresh_edited_post(
        &self,
        conversation_id: &str,
        message_id: &str,
        clear_subject: bool,
    ) -> Result<()> {
        if clear_subject {
            self.store
                .clear_message_subject(conversation_id, message_id)?;
        }
        self.refresh_message(conversation_id, message_id).await?;
        Ok(())
    }

    pub async fn policy_case(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<PolicyCase>> {
        self.resolve(conversation_id).await?;
        let target = self.message_target(conversation_id, message_id)?;
        self.remote.policy_case(&target).await
    }

    /// Reports whether Teams saved the decision. A later sync can repair a failed refresh.
    pub async fn decide_policy(
        &self,
        conversation_id: &str,
        message_id: &str,
        case: &PolicyCase,
        decision: &PolicyDecision,
    ) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        self.remote.decide_policy(&target, case, decision).await?;
        let _ = self.refresh_message(conversation_id, message_id).await;
        Ok(())
    }

    pub async fn report_message(
        &self,
        conversation_id: &str,
        message_id: &str,
        reason: ReportReason,
        explanation: &str,
    ) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        self.remote
            .report_message(&target, reason, explanation)
            .await
    }

    pub async fn soft_delete_message(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        self.write_soft_delete(conversation_id, message_id).await?;
        self.refresh_message(conversation_id, message_id).await?;
        Ok(())
    }

    pub async fn soft_delete_confirmed(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<()> {
        self.write_soft_delete(conversation_id, message_id).await?;
        let _ = self.refresh_message(conversation_id, message_id).await;
        self.store_deleted(conversation_id, message_id)
    }

    /// Teams can still serve the message right after the delete: it is gone all the same.
    pub(crate) fn store_deleted(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        if let Some(record) = self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])?
            .remove(message_id)
            && !record.deleted
        {
            let deleted = MessageRecord {
                deleted: true,
                body_html: String::new(),
                shared_in_main: false,
                ..record
            };
            let delta = self.ingest(conversation_id, vec![deleted])?;
            self.announce(conversation_id, !delta.is_empty());
        }
        Ok(())
    }

    async fn write_soft_delete(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        let user_id = self.my_user_id().await?;
        if let Some(id) = self.cross_post_id(conversation_id, message_id)? {
            return (self.remote)
                .delete_cross_post_in(&id, conversation_id, &user_id)
                .await;
        }
        self.remote.soft_delete_message(&user_id, &target).await
    }

    pub async fn undo_soft_delete_message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<()> {
        let target = self.message_target(conversation_id, message_id)?;
        let user_id = self.my_user_id().await?;
        self.remote
            .undo_soft_delete_message(&user_id, &target)
            .await?;
        self.refresh_message(conversation_id, message_id).await?;
        Ok(())
    }

    fn message_target(&self, conversation_id: &str, message_id: &str) -> Result<MessageTarget> {
        Ok(match self.resolve_stored(conversation_id)? {
            Conversation::Chat => MessageTarget::chat(conversation_id, message_id),
            Conversation::Channel { team_id } => {
                let root_id = self
                    .store
                    .messages_by_id(conversation_id, &[message_id.to_owned()])?
                    .remove(message_id)
                    .and_then(|record| record.reply_to_id);
                MessageTarget::channel(&team_id, conversation_id, message_id, root_id.as_deref())
            }
        })
    }

    pub async fn create_one_on_one(&self, user_id: &str) -> Result<String> {
        let my_user_id = self.my_user_id().await?;
        let chat = self.remote.create_one_on_one(&my_user_id, user_id).await?;
        self.store_new_chat(&chat, &my_user_id)
    }

    pub async fn create_group(&self, user_ids: &[String], topic: Option<&str>) -> Result<String> {
        let my_user_id = self.my_user_id().await?;
        let chat = self
            .remote
            .create_group(&my_user_id, user_ids, topic)
            .await?;
        self.store_new_chat(&chat, &my_user_id)
    }

    fn store_new_chat(&self, chat: &graph::Chat, my_user_id: &str) -> Result<String> {
        self.store
            .upsert_chats(&[self.partner_chat_record(chat, my_user_id)])?;
        let _ = self.events.send(crate::events::CoreEvent::SidebarChanged);
        Ok(chat.id.clone())
    }

    fn seed_sent_images(
        &self,
        record: &MessageRecord,
        html: &str,
        extras: &MessageExtras,
    ) -> Result<()> {
        let uploaded: Vec<_> = crate::stored::images(record)
            .into_iter()
            .filter(|image| external_image_url(&image.url).is_none())
            .filter(|image| crate::ams_video::thumbnail_video_url(&image.url).is_none())
            .collect();
        let order = hosted_image_order(html, extras);
        if uploaded.len() != order.len() {
            return Ok(());
        }
        let seeds: Vec<_> = uploaded
            .iter()
            .zip(order)
            .map(|(image, index)| (image.key(), &extras.images[index]))
            .collect();
        self.seed_images(&seeds)
    }

    /// `None` when Teams' shape cannot be written here (channel images or files, team mentions, no quote).
    async fn quote_reply_via_chatsvc(
        &self,
        conversation: &ConversationRef,
        root_id: Option<&str>,
        quoted: &[MessageRecord],
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Option<(graph::Message, String)>> {
        let in_chat = matches!(conversation, ConversationRef::Chat { .. });
        if !in_chat && (!extras.images.is_empty() || !extras.files.is_empty()) {
            return Ok(None);
        }
        let mut quoted = quoted.to_vec();
        if let Some(unnamed) = quoted.iter().find(|record| record.sender_name.is_none()) {
            let conversation_id = unnamed.conversation_id.clone();
            self.name_records(&conversation_id, &mut quoted).await?;
        }
        let quotes: Vec<_> = quoted.iter().filter_map(teams_quote).collect();
        if quotes.is_empty() {
            return Ok(None);
        }
        if mention_entries(mentions).is_none() {
            return Ok(None);
        }
        let sent = self
            .send_via_chatsvc(conversation, root_id, html, mentions, extras, &quotes)
            .await?;
        Ok(Some((sent.message, sent.html)))
    }

    pub(crate) fn cache_sent(
        &self,
        conversation_id: &str,
        sent: &graph::Message,
        html: &str,
        extras: &MessageExtras,
    ) -> Result<MessageRecord> {
        let mut record = message_record(conversation_id, sent)
            .ok_or(Error::Unsupported("a send answer without a creation time"))?;
        if let Some(links_json) = &extras.links_json {
            record.links_json = links_json.clone();
        }
        let _ = self.seed_sent_images(&record, html, extras);
        self.store.upsert_messages(std::slice::from_ref(&record))?;
        self.update_chat_preview(std::slice::from_ref(&record), false)?;
        // `newest_seen` stays: messages by others may be missing before this one, and the next sync
        // reads only back to it.
        self.announce(conversation_id, true);
        Ok(record)
    }

    async fn fetch_channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<graph::Message> {
        let known = self
            .store
            .messages_by_id(channel_id, &[message_id.to_owned()])?;
        match known
            .get(message_id)
            .and_then(|record| record.reply_to_id.clone())
        {
            Some(root_id) => {
                self.remote
                    .channel_reply(team_id, channel_id, &root_id, message_id)
                    .await
            }
            None => {
                self.remote
                    .channel_message(team_id, channel_id, message_id)
                    .await
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenedPost {
    pub record: MessageRecord,
    pub replies_loaded: bool,
}

pub(crate) fn outgoing(
    conversation: &Conversation,
    html: &str,
    mentions: &[MentionInput],
) -> Result<(String, Vec<OutgoingMention>)> {
    if matches!(conversation, Conversation::Chat) {
        ensure_allowed_in_chat(mentions)?;
    }
    Ok(apply_mentions(html, mentions))
}

/// A channel meeting's chat: its conversation id is the meeting's thread (`19:meeting_…`).
pub(crate) fn is_meeting_thread(conversation_id: &str) -> bool {
    conversation_id.starts_with("19:meeting_")
}

fn chat_confirmed_by_server(chat: &ChatRecord) -> bool {
    chat.last_message_preview.is_some()
        || chat.last_message_deleted
        || chat.last_message_sender_id.is_some()
}

fn one_on_one_partner(chat_id: &str, my_user_id: &str) -> Option<String> {
    let [first, second] = crate::native::one_on_one_ids(chat_id)?;
    if first == second {
        return None;
    }
    if first == my_user_id {
        Some(second)
    } else if second == my_user_id {
        Some(first)
    } else {
        None
    }
}

fn missing_attachment_id() -> Error {
    graph::Error::Upload("the uploaded file has no attachment id".into()).into()
}

fn edited_subject(new: Option<&str>, stored: Option<String>) -> Option<String> {
    match new.map(str::trim) {
        Some("") => stored.map(|_| String::new()),
        Some(subject) => Some(subject.to_owned()),
        None => stored,
    }
}

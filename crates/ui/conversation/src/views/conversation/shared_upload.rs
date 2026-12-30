//! "Upload" in the Shared tab of a chat: the files go to OneDrive and into the chat as a message.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::*;
use teams_core::{FileKind, UploadedFile};

use super::ConversationView;
use crate::app_state::Selection;
use crate::backend::Engine;
use crate::data::one_on_one_bot;
use crate::i18n::{tr, tr_with};
use crate::outgoing::{Outgoing, OutgoingFile};
use crate::runtime;
use crate::views::attachment_tray::{
    LoadedFile, MAX_ATTACHMENTS, display_name, limit_notice, read_attachment,
};

impl ConversationView {
    /// As in Teams: not where someone from outside is in, not with a bot, not where the user
    /// cannot write.
    pub(super) fn can_upload_to_chat(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        else {
            return false;
        };
        let with_bot = state
            .sidebar
            .chats
            .iter()
            .find(|chat| &chat.id == chat_id)
            .is_some_and(|chat| one_on_one_bot(chat, state.directory.me.as_ref()).is_some());
        !self.draft_active
            && (state.mode.demo || state.engine.is_some())
            && !with_bot
            && !state.chat_has_external_member(chat_id)
            && self.write_lock(cx).is_none()
            && self.chat_request(cx).is_none()
    }

    pub(super) fn pick_files_for_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_upload_running || !self.can_upload_to_chat(cx) {
            return;
        }
        let mode = self.app.read(cx).mode;
        if mode.read_only || mode.demo {
            self.tell(tr("conversation.notice.read_only_nothing_sent"), cx);
            return;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.upload_to_chat(conversation_id, paths, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn upload_to_chat(
        &mut self,
        conversation_id: String,
        mut paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.app.read(cx).engine.clone() else {
            return;
        };
        if self.chat_upload_running || paths.is_empty() {
            return;
        }
        let dropped = paths.len().saturating_sub(MAX_ATTACHMENTS);
        paths.truncate(MAX_ATTACHMENTS);
        if dropped > 0 {
            self.tell(limit_notice(dropped), cx);
        }
        self.chat_upload_running = true;
        cx.notify();
        let chat = conversation_id.clone();
        let uploads = runtime::spawn(async move {
            let mut files = Vec::new();
            let mut failures = Vec::new();
            for path in paths {
                let name = display_name(&path);
                let shown = name.clone();
                let loaded = tokio::task::spawn_blocking(move || read_attachment(&path)).await;
                let sent = match loaded {
                    Ok(Ok(file)) => upload(&engine, &chat, name, file).await,
                    Ok(Err(reason)) => Err(reason),
                    Err(_) => Err(not_uploaded(&shown)),
                };
                match sent {
                    Ok(file) => files.push(file),
                    Err(reason) => failures.push(reason),
                }
            }
            (files, failures)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = uploads.await;
            this.update_in(cx, |this, window, cx| {
                this.chat_upload_running = false;
                cx.notify();
                let Ok((files, failures)) = result else {
                    this.tell(tr("attachments.upload_failed"), cx);
                    return;
                };
                if !failures.is_empty() {
                    this.tell(failures.join("\n"), cx);
                }
                if !files.is_empty() {
                    let outgoing = Outgoing {
                        files,
                        ..Outgoing::from_markdown("")
                    };
                    this.send_files(conversation_id, outgoing, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn send_files(
        &mut self,
        conversation_id: String,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_id().as_deref() == Some(conversation_id.as_str()) && self.in_chat() {
            self.send(outgoing, window, cx);
        } else {
            self.send_to_other_chat(conversation_id, outgoing, window, cx);
        }
    }

    fn tell(&mut self, text: String, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.raise_notice(text, None, cx));
    }
}

fn not_uploaded(name: &str) -> String {
    tr_with("conversation.shared.not_uploaded", &[("name", name)])
}

/// A file that the others in the chat could not open does not stay in OneDrive.
async fn upload(
    engine: &Arc<Engine>,
    conversation_id: &str,
    name: String,
    file: LoadedFile,
) -> Result<OutgoingFile, String> {
    let failed = || not_uploaded(&name);
    let uploaded: UploadedFile = engine
        .upload_attachment_file(conversation_id, &name, &file.bytes, |_| {})
        .await
        .map_err(|_| failed())?;
    let (Some(mut reference), Ok(link)) = (
        uploaded.reference(),
        engine.share_attachment(conversation_id, &uploaded).await,
    ) else {
        let _ = engine.discard_attachment(&uploaded).await;
        return Err(failed());
    };
    if let Some(link) = link.filter(|link| !link.is_empty()) {
        reference.content_url = link;
    }
    Ok(OutgoingFile {
        size: file.bytes.len() as u64,
        kind: FileKind::from_name(&name),
        name,
        reference,
        uploaded: Some(uploaded),
        access: None,
    })
}

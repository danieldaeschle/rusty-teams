use chrono::{DateTime, Utc};
use gpui_kit::*;
use store::MessageRecord;

use super::ConversationView;
use crate::notice::short_error;
use crate::restorable_deletes::restore_failed_notice;
use crate::runtime;

impl ConversationView {
    pub(super) fn delete(
        &mut self,
        message_id: &str,
        proposal_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.own_record(message_id, cx) else {
            return;
        };
        if self.deleting_messages.contains(message_id) {
            return;
        }
        let state = self.app.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        let engine = engine.filter(|_| !mode.read_only);
        let personal_session = state.personal_session.clone().filter(|_| !mode.read_only);
        if mode.demo {
            self.remember_delete(&record, Utc::now(), cx);
            if let Some(proposal_id) = &proposal_id {
                crate::agent_api::resolve_reaction_proposal(
                    &self.store(cx),
                    &record.conversation_id,
                    message_id,
                    proposal_id,
                    mcp::ReactionOutcome::Accepted,
                    cx,
                );
            }
            self.store_deleted(record, true, cx);
            return;
        }
        if engine.is_none() && personal_session.is_none() {
            let message = if mode.context == state::account_context::TeamsContext::Personal {
                crate::i18n::tr("notice.personal_delete_unavailable")
            } else {
                crate::i18n::tr("conversation.notice.read_only_not_deleted")
            };
            self.show_notice(&message, cx);
            return;
        }
        if proposal_id
            .as_ref()
            .is_some_and(|id| !crate::agent_api::begin_reaction_execution(&self.store(cx), id, cx))
        {
            return;
        }
        if !self.app.update(cx, |state, _| {
            state
                .restorable_deletes
                .begin(&state.store, &record.conversation_id, message_id)
        }) {
            if let Some(proposal_id) = &proposal_id {
                crate::agent_api::release_reaction_execution(&self.store(cx), proposal_id, cx);
            }
            return;
        }
        self.deleting_messages.insert(message_id.to_owned());
        let personal = engine.is_none();
        let deleted_record = record.clone();
        let (conversation_id, message_id) = (record.conversation_id, record.message_id);
        let (failed_conversation, failed_message) = (conversation_id.clone(), message_id.clone());
        let app = self.app.downgrade();
        let receiver = runtime::spawn(async move {
            if let Some(engine) = engine {
                engine
                    .soft_delete_confirmed(&conversation_id, &message_id)
                    .await
                    .map_err(|error| short_error(&error))
            } else {
                let session = personal_session.expect("personal session");
                let messages = chatsvc::personal::messages(&session);
                chatsvc::personal::delete_message(&messages, &conversation_id, &message_id)
                    .await
                    .map_err(|error| error.to_string())
            }
        });
        let agent_store = self.store(cx);
        cx.spawn(async move |this, cx| {
            let error = match receiver.await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(short_error(&error)),
                Err(_) => Some("cancelled".to_owned()),
            };
            app.update(cx, |state, _| {
                state.restorable_deletes.finish(
                    &state.store,
                    &failed_conversation,
                    &failed_message,
                    error.is_none(),
                );
            })
            .ok();
            if let Some(proposal_id) = &proposal_id {
                cx.update(|cx| {
                    if error.is_some() {
                        crate::agent_api::release_reaction_execution(&agent_store, proposal_id, cx);
                        return;
                    }
                    crate::agent_api::resolve_reaction_proposal(
                        &agent_store,
                        &failed_conversation,
                        &failed_message,
                        proposal_id,
                        mcp::ReactionOutcome::Accepted,
                        cx,
                    );
                });
            }
            this.update(cx, |this, cx| {
                this.deleting_messages.remove(&failed_message);
                let Some(error) = error else {
                    // The engine marks it; without one nothing else does until the next sync.
                    if personal {
                        this.store_deleted(deleted_record, true, cx);
                    }
                    return;
                };
                this.show_notice(
                    &crate::i18n::tr_with(
                        "conversation.notice.delete_failed",
                        &[("error", &error)],
                    ),
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn undo_delete(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let Some(record) = self.deleted_own_record(message_id, cx) else {
            return;
        };
        let state = self.app.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        let personal_session = state.personal_session.clone().filter(|_| !mode.read_only);
        if mode.read_only && !mode.demo {
            return;
        }
        let forgotten = self.app.update(cx, |state, _| {
            state.restorable_deletes.forget(
                &state.store,
                &record.conversation_id,
                &record.message_id,
            )
        });
        let Some(deleted_at) = forgotten else {
            self.rebuild(false, cx);
            return;
        };
        let engine = engine.filter(|_| !mode.demo);
        let personal_session = personal_session.filter(|_| !mode.demo);
        self.store_deleted(record.clone(), false, cx);
        if engine.is_none() && personal_session.is_none() {
            return;
        }
        let (conversation_id, message_id) =
            (record.conversation_id.clone(), record.message_id.clone());
        let receiver = runtime::spawn(async move {
            if let Some(engine) = engine {
                engine
                    .undo_soft_delete_message(&conversation_id, &message_id)
                    .await
                    .map_err(|error| short_error(&error))
            } else {
                let session = personal_session.expect("personal session");
                let messages = chatsvc::personal::messages(&session);
                chatsvc::personal::undelete_message(&messages, &conversation_id, &message_id)
                    .await
                    .map_err(|error| error.to_string())
            }
        });
        cx.spawn(async move |this, cx| {
            if matches!(receiver.await, Ok(Ok(()))) {
                return;
            }
            this.update(cx, |this, cx| {
                this.remember_delete(&record, deleted_at, cx);
                this.store_deleted(record, true, cx);
                this.show_notice(&restore_failed_notice(), cx);
            })
            .ok();
        })
        .detach();
    }

    fn remember_delete(
        &mut self,
        record: &MessageRecord,
        deleted_at: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        self.app.update(cx, |state, _| {
            state.restorable_deletes.remember(
                &state.store,
                &record.conversation_id,
                &record.message_id,
                deleted_at,
            )
        });
    }

    fn store_deleted(&mut self, mut record: MessageRecord, deleted: bool, cx: &mut Context<Self>) {
        record.deleted = deleted;
        let _ = self
            .app
            .read(cx)
            .store
            .upsert_messages(std::slice::from_ref(&record));
        self.rebuild(false, cx);
    }

    fn deleted_own_record(&self, message_id: &str, cx: &App) -> Option<MessageRecord> {
        let conversation_id = self.conversation_id()?;
        let my_user_id = self.my_user_id(cx)?;
        self.app
            .read(cx)
            .store
            .messages_by_id(&conversation_id, &[message_id.to_owned()])
            .ok()?
            .remove(message_id)
            .filter(|record| record.deleted && record.sender_id.as_deref() == Some(&my_user_id))
    }
}

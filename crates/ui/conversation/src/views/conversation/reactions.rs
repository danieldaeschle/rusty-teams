use super::*;

use super::super::message_actions::ReactionAdder;
use super::super::reaction_picker::{Offer, PickHandler};
use super::super::reaction_pills::{ReactionControls, ReactionPopover};
use crate::emoticons;
use crate::notice::short_error;
use crate::people::resolve_names;
use crate::reaction_model::UNKNOWN_REACTOR;
use crate::rows::{
    Row, api_reaction, apply_pending_reactions, has_own_reaction, own_reaction_glyph,
    reaction_glyph, set_own_reaction,
};
use crate::runtime;
use chrono::Utc;
use std::collections::HashSet;
use std::rc::Rc;

impl ConversationView {
    pub(super) fn unknown_reactor_ids(&self) -> Vec<String> {
        self.rows
            .borrow()
            .iter()
            .flat_map(Row::messages)
            .flat_map(|message| message.reactions.iter())
            .flat_map(|chip| chip.reactors.iter())
            .filter(|reactor| reactor.name == UNKNOWN_REACTOR)
            .filter_map(|reactor| reactor.user_id.clone())
            .collect()
    }
    pub(super) fn refresh_reactor_names(&mut self, cx: &mut Context<Self>) {
        if self.current.is_none() {
            return;
        }
        let unknown = self.unknown_reactor_ids();
        if unknown.is_empty() {
            return;
        }
        let names = resolve_names(self.app.read(cx), &unknown);
        if !names.is_empty() {
            self.rebuild(false, cx);
        }
    }
    pub(super) fn drop_stale_reaction_details(&mut self) {
        let Some(details) = self.reaction_details.as_ref() else {
            return;
        };
        let present = self
            .rows
            .borrow()
            .iter()
            .flat_map(Row::messages)
            .any(|message| {
                message.key == details.message_key
                    && message
                        .reactions
                        .iter()
                        .any(|chip| chip.glyph() == details.anchor_glyph)
            });
        if !present {
            self.reaction_details = None;
        }
    }
    pub(super) fn open_reaction_details(
        &mut self,
        message_key: &str,
        glyph: &str,
        cx: &mut Context<Self>,
    ) {
        let multiple_kinds = self
            .rows
            .borrow()
            .iter()
            .flat_map(Row::messages)
            .any(|message| message.key == message_key && message.reactions.len() > 1);
        self.reaction_details = Some(ReactionDetails {
            message_key: message_key.to_owned(),
            anchor_glyph: glyph.to_owned(),
            tab: multiple_kinds.then(|| glyph.to_owned()),
        });
        cx.notify();
    }
    pub(super) fn select_reaction_tab(&mut self, tab: Option<String>, cx: &mut Context<Self>) {
        if let Some(details) = self.reaction_details.as_mut() {
            details.tab = tab;
            cx.notify();
        }
    }
    pub(super) fn close_reaction_details(&mut self, cx: &mut Context<Self>) {
        if self.reaction_details.take().is_some() {
            cx.notify();
        }
    }
    /// The mouse can have opened the list of another message meanwhile, which stays open.
    pub(super) fn close_reaction_details_of(&mut self, message: &str, cx: &mut Context<Self>) {
        let is_open = |details: &ReactionDetails| details.message_key == message;
        if self.reaction_details.as_ref().is_some_and(is_open) {
            self.close_reaction_details(cx);
        }
    }
    pub(super) fn reaction_controls(&self, key: &str, view: WeakEntity<Self>) -> ReactionControls {
        let open = {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |glyph: &str, cx: &mut App| {
                view.update(cx, |this, cx| this.open_reaction_details(&key, glyph, cx))
                    .ok();
            })
        };
        let select_tab = {
            let view = view.clone();
            Rc::new(move |tab: Option<String>, cx: &mut App| {
                view.update(cx, |this, cx| this.select_reaction_tab(tab, cx))
                    .ok();
            })
        };
        let close = Rc::new(move |cx: &mut App| {
            view.update(cx, |this, cx| this.close_reaction_details(cx))
                .ok();
        });
        let popover = self
            .reaction_details
            .as_ref()
            .filter(|details| details.message_key == key)
            .map(|details| ReactionPopover {
                anchor_glyph: details.anchor_glyph.clone(),
                tab: details.tab.clone(),
            });
        ReactionControls {
            open,
            select_tab,
            close,
            popover,
        }
    }
    pub(super) fn toggle_reaction(
        &mut self,
        message_id: &str,
        glyph: &str,
        cx: &mut Context<Self>,
    ) {
        self.change_reaction(message_id, glyph, ReactionChange::Toggle, None, cx);
    }
    pub(super) fn change_reaction(
        &mut self,
        message_id: &str,
        glyph: &str,
        change: ReactionChange,
        accepted_proposal: Option<String>,
        cx: &mut Context<Self>,
    ) -> ReactionAttempt {
        let Some(conversation_id) = self.conversation_id() else {
            return ReactionAttempt::Blocked;
        };
        let state = self.app.read(cx);
        let (mode, engine, store) = (state.mode, state.engine.clone(), state.store.clone());
        let personal_session = state.personal_session.clone().filter(|_| !mode.read_only);
        let engine = engine.filter(|_| !mode.read_only);
        if !mode.demo && engine.is_none() && personal_session.is_none() {
            let message = if mode.context == state::account_context::TeamsContext::Personal {
                crate::i18n::tr("notice.personal_reaction_unavailable")
            } else {
                crate::i18n::tr("conversation.notice.read_only_reaction")
            };
            self.show_notice(&message, cx);
            return ReactionAttempt::Blocked;
        }
        let my_user_id = self.my_user_id(cx);
        let Some(mut record) = store
            .messages_by_id(&conversation_id, &[message_id.to_owned()])
            .ok()
            .and_then(|mut found| found.remove(message_id))
        else {
            return ReactionAttempt::MissingMessage;
        };
        let wanted = reaction_glyph(glyph);
        if accepted_proposal.is_some()
            && (my_user_id.is_none()
                || self
                    .pending_reactions
                    .get(message_id)
                    .is_some_and(|entries| {
                        entries.iter().any(|(pending, _)| {
                            emoticons::without_tone(pending) == emoticons::without_tone(&wanted)
                        })
                    }))
        {
            return ReactionAttempt::Blocked;
        }
        let mut visible = teams_core::reactions(&record);
        apply_pending_reactions(
            &mut visible,
            self.pending_reactions.get(message_id),
            my_user_id.as_deref(),
            Utc::now(),
        );
        let added = !has_own_reaction(&visible, glyph, my_user_id.as_deref());
        let unchanged = match change {
            ReactionChange::Toggle => false,
            ReactionChange::Add => !added,
            ReactionChange::Remove => added,
        };
        if unchanged {
            return ReactionAttempt::AlreadyThere;
        }
        let skin_tone = teams_core::skin_tone(&store);
        let wanted = if added {
            wanted
        } else {
            let own = own_reaction_glyph(&visible, glyph, my_user_id.as_deref()).unwrap_or(wanted);
            if emoticons::without_tone(&own) == own {
                emoticons::with_tone(&own, skin_tone)
            } else {
                own
            }
        };
        let glyph = wanted.as_str();
        if engine.is_none() && personal_session.is_none() {
            let mut reactions = teams_core::reactions(&record);
            set_own_reaction(
                &mut reactions,
                glyph,
                my_user_id.as_deref(),
                added,
                Utc::now(),
            );
            record.reactions_json = serde_json::to_string(&reactions).unwrap_or_default();
            let _ = store.upsert_messages(std::slice::from_ref(&record));
            if added {
                self.record_reaction_use(glyph, cx);
            }
            self.rebuild(false, cx);
            return ReactionAttempt::Acted;
        }
        if accepted_proposal
            .as_ref()
            .is_some_and(|id| !crate::agent_api::begin_reaction_execution(&self.store(cx), id, cx))
        {
            return ReactionAttempt::Blocked;
        }
        let entries = self
            .pending_reactions
            .entry(message_id.to_owned())
            .or_default();
        entries.retain(|(pending, _)| {
            emoticons::without_tone(pending) != emoticons::without_tone(&wanted)
        });
        entries.push((wanted.clone(), added));
        self.refresh_rows(cx);
        let (message_id, glyph) = (message_id.to_owned(), glyph.to_owned());
        let reaction_type = api_reaction(&wanted);
        let receiver = runtime::spawn({
            let (conversation_id, message_id) = (conversation_id.clone(), message_id.clone());
            async move {
                if let Some(engine) = engine {
                    let outcome = if added {
                        engine
                            .set_reaction(&conversation_id, &message_id, &reaction_type)
                            .await
                    } else {
                        engine
                            .unset_reaction(&conversation_id, &message_id, &reaction_type)
                            .await
                    };
                    outcome.map_err(|error| short_error(&error))
                } else {
                    let session = personal_session.expect("personal session");
                    let messages = chatsvc::personal::messages(&session);
                    let outcome = if added {
                        chatsvc::personal::set_reaction(
                            &messages,
                            &conversation_id,
                            &message_id,
                            &reaction_type,
                        )
                        .await
                    } else {
                        chatsvc::personal::unset_reaction(
                            &messages,
                            &conversation_id,
                            &message_id,
                            &reaction_type,
                        )
                        .await
                    };
                    outcome.map_err(|error| error.to_string())
                }
            }
        });
        let agent_store = self.store(cx);
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(_) => Err("cancelled".to_owned()),
            };
            if let Some(proposal_id) = &accepted_proposal {
                cx.update(|cx| {
                    if outcome.is_ok() {
                        crate::agent_api::resolve_reaction_proposal(
                            &agent_store,
                            &conversation_id,
                            &message_id,
                            proposal_id,
                            mcp::ReactionOutcome::Accepted,
                            cx,
                        );
                    } else {
                        crate::agent_api::release_reaction_execution(&agent_store, proposal_id, cx);
                    }
                });
            }
            this.update(cx, |this, cx| {
                this.finish_reaction(&conversation_id, &message_id, &glyph, added, outcome, cx)
            })
            .ok();
        })
        .detach();
        ReactionAttempt::Started
    }
    pub(super) fn finish_reaction(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        glyph: &str,
        added: bool,
        outcome: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        let wanted = reaction_glyph(glyph);
        let store = self.app.read(cx).store.clone();
        if outcome.is_ok() {
            let my_user_id = self.my_user_id(cx);
            if let Some(mut record) = store
                .messages_by_id(conversation_id, &[message_id.to_owned()])
                .ok()
                .and_then(|mut found| found.remove(message_id))
            {
                let mut reactions = teams_core::reactions(&record);
                set_own_reaction(
                    &mut reactions,
                    glyph,
                    my_user_id.as_deref(),
                    added,
                    Utc::now(),
                );
                record.reactions_json = serde_json::to_string(&reactions).unwrap_or_default();
                let _ = store.upsert_messages(std::slice::from_ref(&record));
            }
            if added {
                self.record_reaction_use(glyph, cx);
            }
        }
        if let Some(entries) = self.pending_reactions.get_mut(message_id) {
            entries.retain(|entry| *entry != (wanted.clone(), added));
            if entries.is_empty() {
                self.pending_reactions.remove(message_id);
            }
        }
        self.refresh_rows(cx);
        if let Err(error) = outcome {
            self.show_notice(
                &crate::i18n::tr_with(
                    "conversation.notice.reaction_failed",
                    &[("error", &error.to_string())],
                ),
                cx,
            );
        }
    }
    pub(super) fn record_reaction_use(&mut self, glyph: &str, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        self.recent.update(cx, |recent, cx| {
            recent.reload(&store);
            recent.record_use(&emoticons::without_tone(glyph));
            recent.save(&store);
            cx.notify();
        });
    }
    pub(super) fn reaction_handler(&self, key: &str, view: WeakEntity<Self>) -> PickHandler {
        let key = key.to_owned();
        Rc::new(move |glyph, _, cx| {
            view.update(cx, |this, cx| this.toggle_reaction(&key, glyph, cx))
                .ok();
        })
    }
    pub(super) fn reaction_adder(
        &self,
        key: &str,
        mine: HashSet<String>,
        view: WeakEntity<Self>,
    ) -> ReactionAdder {
        let key_owned = key.to_owned();
        let pin = {
            let (view, key) = (view.clone(), key_owned.clone());
            Rc::new(move |open: bool, _: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| this.set_pinned(&key, open, cx))
                    .ok();
            })
        };
        let done = {
            let (view, key) = (view.clone(), key_owned.clone());
            Rc::new(move |_: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| this.suppress_toolbar(&key, cx))
                    .ok();
            })
        };
        ReactionAdder {
            key: key_owned,
            picker: self.picker.clone(),
            react: self.reaction_handler(key, view),
            done,
            mine,
            pin,
            offer: self.reaction_offer(),
        }
    }

    /// A chat reacts through Teams reaction keys only; a channel also takes any emoji.
    pub(super) fn reaction_offer(&self) -> Offer {
        if self.chat_id().is_some() {
            Offer::ChatReactions
        } else {
            Offer::Any
        }
    }
}

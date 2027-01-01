//! What agents ask in the chat in front has no notification: a screen reader says it.

use std::sync::Arc;

use app_ui_kit::spoken::joined;
use gpui_kit::*;
use store::Store;

use super::ConversationView;
use crate::agent_api::{self, ProposalEntry, ProposalStatus, changes, pending::PendingKind};
use crate::views::proposal_card::{free_writing_words, revision_words, title_words};

struct Asked {
    /// Said once. It holds no translated words, which another language would make new.
    key: String,
    words: String,
}

fn draft_key(id: &str, status: &ProposalStatus) -> String {
    format!("{id} {status:?}")
}

impl ConversationView {
    /// What nobody can hear now, in a window behind others, waits until it can be heard.
    pub(super) fn say_what_agents_ask(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.agents_conversation(cx) else {
            return;
        };
        if !self.says_messages_of(&conversation_id) || !self.draws_agent_cards(cx) {
            return;
        }
        let asked = asked_in(&self.store(cx), &conversation_id, cx);
        let keys = asked.iter().map(|asked| asked.key.clone()).collect();
        let heard = std::mem::replace(&mut self.heard_from_agents, keys);
        let news = asked.into_iter().filter(|it| !heard.contains(&it.key));
        let words = joined(news.map(|it| it.words));
        if !words.is_empty() {
            self.say(words, cx);
        }
    }

    /// A screen reader can start after the chat was opened, and another tab hides the cards.
    pub(super) fn start_reading_aloud(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.new_messages.read_aloud = window.is_a11y_active();
        let reads_cards = self.new_messages.read_aloud && self.draws_agent_cards(cx);
        let read_cards_before = std::mem::replace(&mut self.reads_agent_cards, reads_cards);
        if reads_cards && !read_cards_before {
            self.say_what_agents_ask_later(cx);
        }
    }

    fn draws_agent_cards(&self, cx: &App) -> bool {
        let shows_messages = !self.shared_active() && !self.shows_recap() && !self.web_tab_active();
        shows_messages
            && !self.draft_active
            && self.chat_request(cx).is_none()
            && self.active_forward_selection(cx).is_none()
    }

    pub(super) fn fail_draft(
        &mut self,
        entry: &ProposalEntry,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        self.say_next_failure(entry);
        agent_api::fail_proposal(&self.store(cx), &entry.proposal.conversation_id, reason, cx);
    }

    /// A draft that fails again for the same reason says so again.
    pub(super) fn say_next_failure(&mut self, entry: &ProposalEntry) {
        if matches!(entry.status, ProposalStatus::Failed { .. }) {
            let failure = draft_key(&entry.proposal.id, &entry.status);
            self.heard_from_agents.retain(|key| *key != failure);
        }
    }

    /// The chat that opens now says what waits in it.
    pub(super) fn say_what_agents_ask_after_opening(&mut self, cx: &mut Context<Self>) {
        self.heard_from_agents.clear();
        self.say_what_agents_ask_later(cx);
    }

    fn say_what_agents_ask_later(&self, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            view.update(cx, |this, cx| this.say_what_agents_ask(cx))
                .ok();
        });
    }
}

fn asked_in(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Vec<Asked> {
    let draft = agent_api::proposal(store, conversation_id, cx)
        .filter(|entry| entry.status != ProposalStatus::Uploading)
        .map(|entry| Asked {
            key: draft_key(&entry.proposal.id, &entry.status),
            words: title_words(&entry),
        });
    let changes = changes::pending_in(store, conversation_id, cx)
        .into_iter()
        .map(|change| Asked {
            words: changes::header(&change),
            key: change.id,
        });
    draft
        .into_iter()
        .chain(revision_in(store, conversation_id, cx))
        .chain(free_writing_in(store, conversation_id, cx))
        .chain(changes)
        .chain(asked_of_messages(store, conversation_id, cx))
        .collect()
}

fn revision_in(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Option<Asked> {
    let revision = agent_api::revision(store, conversation_id, cx)?;
    let agent = agent_api::agent_label(revision.agent.as_deref());
    let reaches_agent = agent_api::revision_reaches_agent(store, &revision, cx);
    Some(Asked {
        key: format!("{} revision {reaches_agent}", revision.proposal_id),
        words: revision_words(agent, &revision.feedback, reaches_agent),
    })
}

fn free_writing_in(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Option<Asked> {
    let grant = agent_api::free_writing(store, conversation_id, cx)?;
    let agent = agent_api::agent_label(grant.agent.as_deref());
    Some(Asked {
        key: format!("free writing until {:?}", grant.until),
        words: free_writing_words(agent, grant.until),
    })
}

/// Reactions, edits and deletions, which are drawn under their message.
fn asked_of_messages(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Vec<Asked> {
    agent_api::pending_proposals(store, cx)
        .into_iter()
        .filter(|pending| pending.conversation_id == conversation_id)
        .filter(|pending| !matches!(pending.kind, PendingKind::Reply { .. }))
        .map(|pending| Asked {
            words: joined([pending.title(), pending.detail()]),
            key: pending.id,
        })
        .collect()
}

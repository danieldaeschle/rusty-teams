use crate::sidebar_model::ChannelKind;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use chrono::Utc;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use mcp::{MessageAction, Outcome, ReactionOutcome};
use store::{MessageImportance, Store};
use teams_core::MentionInput;

use super::{ConversationView, ReactionAttempt, ReactionChange};
use crate::active_locale::localized_input;
use crate::agent_api::{self, ProposalEntry};
use crate::agent_direct::{files_refusal, urgent_refusal};
use crate::i18n::tr;
use crate::outbox::new_outbox_id;
use crate::rows::reaction_glyph;
use crate::views::attachment_tray::Destination;
use crate::views::composer::{ComposerEvent, ReplyPreview};
use crate::views::proposal_card::{
    self, AllowAction, CardActions, FeedbackField, needs_upload, outgoing_for,
};
use crate::views::proposal_parts::{CardAction, mentions, picture_files};

const QUOTE_CHARS: usize = 80;

pub(super) struct Feedback {
    proposal_id: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl ConversationView {
    /// Above the chat composer the free-writing bar floats over the timeline, so the chat is not cut off above it.
    pub(super) fn render_floating_free_writing_bar(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.draft_active {
            return None;
        }
        let conversation_id = self.agents_conversation(cx)?;
        if agent_api::proposal(&self.store(cx), &conversation_id, cx).is_some() {
            return None;
        }
        self.render_free_writing_bar(&conversation_id, cx)
    }

    pub(super) fn render_proposal_card(
        &self,
        floating_free_writing: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.draft_active {
            return None;
        }
        let conversation_id = self.agents_conversation(cx)?;
        let Some(entry) = agent_api::proposal(&self.store(cx), &conversation_id, cx) else {
            let bars: Vec<AnyElement> = [
                self.render_revision_bar(&conversation_id, cx),
                (!floating_free_writing)
                    .then(|| self.render_free_writing_bar(&conversation_id, cx))
                    .flatten(),
            ]
            .into_iter()
            .flatten()
            .collect();
            return (!bars.is_empty()).then(|| div().flex_none().children(bars).into_any_element());
        };
        let quote = entry
            .proposal
            .reply_to_message_id
            .as_deref()
            .and_then(|message_id| self.reply_target(message_id, cx))
            .map(|(_, preview)| preview)
            .or_else(|| self.forwarded_preview(&entry.proposal, cx))
            .map(|preview| {
                let excerpt: String = preview.excerpt.chars().take(QUOTE_CHARS).collect();
                format!("{}: {excerpt}", preview.author)
            });
        let view = cx.entity();
        // An MCP client may replace a draft between rendering and the click.
        let allow_id = entry.proposal.id.clone();
        let action = |handler: fn(&mut Self, &mut Window, &mut Context<Self>)| -> CardAction {
            let view = view.clone();
            let id = entry.proposal.id.clone();
            Rc::new(move |window, cx| {
                view.update(cx, |this, cx| {
                    if this
                        .pending_proposal(cx)
                        .is_some_and(|(_, entry)| entry.proposal.id == id)
                    {
                        handler(this, window, cx);
                    }
                })
            })
        };
        let allow_view = view.clone();
        let actions = CardActions {
            store: self.store(cx),
            send: action(Self::send_proposal),
            edit: action(Self::edit_proposal),
            discard: action(Self::discard_proposal),
            allow: self.offers_free_writing(cx).then(|| -> AllowAction {
                Rc::new(move |minutes, window, cx| {
                    allow_view.update(cx, |this, cx| {
                        if this
                            .pending_proposal(cx)
                            .is_some_and(|(_, entry)| entry.proposal.id == allow_id)
                        {
                            this.send_and_allow(minutes, window, cx);
                        }
                    })
                })
            }),
            request_changes: action(Self::open_feedback),
        };
        let field = self
            .feedback
            .as_ref()
            .filter(|feedback| feedback.proposal_id == entry.proposal.id)
            .map(|feedback| FeedbackField {
                input: feedback.input.clone(),
                submit: action(Self::submit_feedback),
                cancel: action(Self::close_feedback),
            });
        let max_height = px(proposal_card::max_height(f32::from(
            window.viewport_size().height,
        )));
        let card = proposal_card::render(
            &entry,
            quote,
            actions,
            field.as_ref(),
            Utc::now(),
            max_height,
            cx,
        );
        let stop_bar = self.render_free_writing_bar(&conversation_id, cx);
        Some(
            div()
                .flex_none()
                .child(card)
                .children(stop_bar)
                .into_any_element(),
        )
    }

    fn render_revision_bar(
        &self,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let revision = agent_api::revision(&self.store(cx), conversation_id, cx)?;
        let agent = agent_api::agent_label(revision.agent.as_deref());
        let take_over =
            (!agent_api::revision_reaches_agent(&self.store(cx), &revision, cx)).then(|| {
                let view = cx.entity();
                let action: CardAction = Rc::new(move |window, cx| {
                    view.update(cx, |this, cx| this.write_revision_myself(window, cx));
                });
                action
            });
        let (store, conversation_id) = (self.store(cx), conversation_id.to_owned());
        let dismiss: CardAction =
            Rc::new(move |_, cx| agent_api::dismiss_revision(&store, &conversation_id, cx));
        Some(
            proposal_card::revision_bar(
                agent,
                &revision.summary(),
                &revision.feedback,
                take_over,
                dismiss,
            )
            .into_any_element(),
        )
    }

    fn write_revision_myself(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.agents_conversation(cx) else {
            return;
        };
        let Some(revision) = agent_api::revision(&self.store(cx), &conversation_id, cx) else {
            return;
        };
        let mentions: Vec<_> = revision
            .mentions
            .iter()
            .map(|mention| MentionInput::user(&mention.user_id, &mention.name))
            .collect();
        let Ok(stored) = self
            .app
            .read(cx)
            .store
            .agent_proposal_images(&revision.proposal_id)
        else {
            return;
        };
        let (images, files) = mcp::stored_attachments(stored);
        // Send would drop the files, and the revision with them is gone once it is loaded.
        if let Some(reason) = files_refusal(self.app.read(cx), &conversation_id, &files) {
            self.show_notice(&reason, cx);
            return;
        }
        let pictures = images
            .into_iter()
            .map(|image| (image.name, image.bytes.to_vec()))
            .collect();
        if self.load_draft(
            &revision.original_text,
            &mentions,
            (pictures, &files, revision.gif.as_ref()),
            (
                revision.reply_to_message_id.as_deref(),
                revision.subject.as_deref(),
                MessageImportance::from_stored(revision.importance.as_deref()),
            ),
            window,
            cx,
        ) {
            agent_api::dismiss_revision(&self.store(cx), &conversation_id, cx);
        }
    }

    fn open_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, entry)) = self.pending_proposal(cx) else {
            return;
        };
        let agent = agent_api::agent_label(entry.proposal.agent.as_deref());
        let placeholder = move || {
            crate::i18n::tr_with("proposal.request_changes_placeholder", &[("agent", agent)])
        };
        let input = localized_input(placeholder, window, cx);
        input.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_feedback_event);
        self.feedback = Some(Feedback {
            proposal_id: entry.proposal.id.clone(),
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn on_feedback_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { .. } = event {
            self.submit_feedback(window, cx);
        }
    }

    fn submit_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(conversation_id), Some(feedback)) =
            (self.agents_conversation(cx), self.feedback.as_ref())
        else {
            return;
        };
        let text = feedback.input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        agent_api::request_revision(
            &self.store(cx),
            &conversation_id,
            &feedback.proposal_id,
            &text,
            cx,
        );
        self.close_feedback(window, cx);
    }

    fn close_feedback(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.feedback = None;
        cx.notify();
    }

    fn render_free_writing_bar(
        &self,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let grant = agent_api::free_writing(&self.store(cx), conversation_id, cx)?;
        let agent = agent_api::agent_label(grant.agent.as_deref());
        let (store, conversation_id) = (self.store(cx), conversation_id.to_owned());
        let stop: CardAction =
            Rc::new(move |_, cx| agent_api::stop_free_writing(&store, &conversation_id, cx));
        Some(proposal_card::free_writing_bar(agent, grant.until, stop).into_any_element())
    }

    /// What an agent writes on its own goes through the engine, which a personal account lacks.
    fn offers_free_writing(&self, cx: &App) -> bool {
        self.app.read(cx).personal_session.is_none()
    }

    fn send_and_allow(&mut self, minutes: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((conversation_id, entry)) = self.pending_proposal(cx) else {
            return;
        };
        if self.try_send_proposal(window, cx) {
            agent_api::allow_free_writing(
                &self.store(cx),
                &conversation_id,
                minutes,
                &entry.proposal,
                cx,
            );
        }
    }

    pub(super) fn report_composer_activity(&self, event: &ComposerEvent, cx: &App) {
        let Some(conversation_id) = self.agents_conversation(cx).filter(|_| !self.draft_active)
        else {
            return;
        };
        match event {
            ComposerEvent::Typing => agent_api::user_typing(&self.store(cx), &conversation_id, cx),
            ComposerEvent::Submit(_) => agent_api::user_sent(&self.store(cx), &conversation_id, cx),
            _ => {}
        }
    }

    /// Names the account in every call to the agents' service.
    pub(super) fn store(&self, cx: &App) -> Arc<Store> {
        self.app.read(cx).store.clone()
    }

    /// Agents work with home orgs only, and the notes chat of every org has the same id.
    pub(super) fn agents_conversation(&self, cx: &App) -> Option<String> {
        self.conversation_id()
            .filter(|_| agent_api::owns_store(&self.app.read(cx).store, cx))
    }

    fn pending_proposal(&self, cx: &App) -> Option<(String, ProposalEntry)> {
        let conversation_id = self.agents_conversation(cx)?;
        let entry = agent_api::proposal(&self.store(cx), &conversation_id, cx)?;
        Some((conversation_id, entry))
    }

    /// What a draft forwards, from the chat it comes from.
    fn forwarded_preview(&self, proposal: &mcp::Proposal, cx: &App) -> Option<ReplyPreview> {
        let from = proposal.forward.as_ref()?;
        let state = self.app.read(cx);
        let record = state.message_record(&from.conversation_id, &from.message_id)?;
        Some(ReplyPreview {
            message_id: record.message_id.clone(),
            author: record
                .sender_name
                .clone()
                .unwrap_or_else(|| tr("common.unknown")),
            excerpt: crate::rows::reply_excerpt(&record),
        })
    }

    fn send_proposal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.try_send_proposal(window, cx);
    }

    fn try_send_proposal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((conversation_id, entry)) = self.pending_proposal(cx) else {
            return false;
        };
        let state = self.app.read(cx);
        let destination = Destination::of(Some(&conversation_id), &state.store);
        let refusal = if state.mode.read_only || state.mode.demo {
            Some(tr("proposal.read_only"))
        } else if state.engine.is_none()
            && (state.personal_session.is_none() || !sends_as_typed(&entry.proposal))
        {
            Some(tr("proposal.not_connected"))
        } else {
            None
        };
        if let Some(reason) = refusal {
            self.fail_draft(&entry, reason, cx);
            return false;
        }
        if needs_upload(&entry, destination) {
            self.show_notice(&crate::i18n::tr("conversation.notice.large_images"), cx);
            self.edit_proposal(window, cx);
            return false;
        }
        if entry
            .proposal
            .send_at
            .is_some_and(|send_at| send_at <= Utc::now())
        {
            self.fail_draft(&entry, tr("base.schedule.past"), cx);
            return false;
        }
        if let Some(reason) = urgent_refusal(self.app.read(cx), &entry.proposal) {
            self.fail_draft(&entry, reason, cx);
            return false;
        }
        if !sends_as_typed(&entry.proposal) {
            self.say_next_failure(&entry);
            return crate::agent_direct::send_message(&self.app, entry, cx);
        }
        let target = entry
            .proposal
            .reply_to_message_id
            .as_deref()
            .and_then(|message_id| self.reply_target(message_id, cx));
        let thread_root = target
            .as_ref()
            .filter(|_| self.in_feed())
            .map(|(record, _)| {
                record
                    .reply_to_id
                    .clone()
                    .unwrap_or_else(|| record.message_id.clone())
            });
        let quote = target
            .filter(|(record, _)| !self.in_feed() || record.reply_to_id.is_some())
            .map(|(_, preview)| preview);
        let outgoing = outgoing_for(&entry, quote, destination, &self.app.read(cx).custom_emoji);
        let outbox_id = new_outbox_id();
        agent_api::expect_delivery(&self.store(cx), &entry.proposal.id, &outbox_id, cx);
        if thread_root.is_none() {
            self.leave_detached(cx);
        }
        self.send_as(outbox_id, outgoing, thread_root, window, cx);
        agent_api::resolve_proposal(&self.store(cx), &conversation_id, Outcome::Sent, cx);
        true
    }

    /// The composer uploads right away and replaces what it holds.
    fn check_file_edit(
        &self,
        entry: &ProposalEntry,
        destination: Destination,
        cx: &App,
    ) -> Result<(), String> {
        let state = self.app.read(cx);
        let proposal = &entry.proposal;
        if let Some(reason) = files_refusal(state, &proposal.conversation_id, &proposal.files) {
            return Err(reason);
        }
        if state.mode.read_only || !agent_api::owns_store(&state.store, cx) {
            return Err(tr("proposal.read_only"));
        }
        if !state.mode.demo
            && state
                .engine
                .as_ref()
                .is_none_or(|engine| !Arc::ptr_eq(engine.store(), &state.store))
        {
            return Err(tr("proposal.not_connected"));
        }
        let reply = entry.proposal.reply_to_message_id.as_deref();
        let answered = reply.and_then(|id| self.reply_target(id, cx));
        if destination == Destination::Channel && reply.is_some() && answered.is_none() {
            return Err(tr("agent_run.message_gone"));
        }
        let root = answered.map(|(record, _)| record.reply_to_id.unwrap_or(record.message_id));
        if let Some(open) = self.mode_thread_root()
            && root.as_ref() != Some(&open)
        {
            return Err(tr("proposal.return_to_posts"));
        }
        let composer = if self.in_feed()
            && let Some(root) = &root
        {
            if self.channel_kind(cx) == ChannelKind::Threads {
                // The answer to a thread is written in the pane, which may hold a draft already,
                // also while it is closed.
                if self.pane_root() != Some(root.as_str()) {
                    if self.keeps_pane(root) {
                        return Err(tr("proposal.composer_busy"));
                    }
                    let key = format!(
                        "{};messageid={root}",
                        self.conversation_id().unwrap_or_default()
                    );
                    if self.app.read(cx).store.draft(&key).ok().flatten().is_some() {
                        return Err(tr("proposal.composer_busy"));
                    }
                }
                self.pane_root()
                    .filter(|open| open == root)
                    .and_then(|_| self.pane_composer(cx))
            } else {
                if self.has_kept_reply(root) {
                    return Err(tr("proposal.composer_busy"));
                }
                self.reply_composer()
                    .filter(|_| self.reply_root() == Some(root))
                    .cloned()
            }
        } else {
            Some(self.composer.clone())
        };
        let begun_post = self.in_feed()
            && root.is_none()
            && (self.has_subject(cx) || self.composer.read(cx).has_headline(cx));
        if begun_post
            || composer.is_some_and(|composer| {
                let composer = composer.read(cx);
                composer.is_editing() || !composer.is_empty(cx)
            })
        {
            return Err(tr("proposal.composer_busy"));
        }
        Ok(())
    }

    fn edit_proposal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((conversation_id, entry)) = self.pending_proposal(cx) else {
            return;
        };
        if entry.status == agent_api::ProposalStatus::Uploading || entry.proposal.goes_as_it_is() {
            return;
        }
        let reply_to = entry.proposal.reply_to_message_id.as_deref();
        let state = self.app.read(cx);
        let destination = Destination::of(Some(&conversation_id), &state.store);
        let uploads = !entry.proposal.files.is_empty() || needs_upload(&entry, destination);
        if uploads {
            if let Err(reason) = self.check_file_edit(&entry, destination, cx) {
                self.show_notice(&reason, cx);
                return;
            }
            // A newer draft took its place and its card is about to show.
            if !agent_api::take_for_edit(&self.store(cx), &entry.proposal, cx) {
                return;
            }
        }
        // The draft is taken already: in a chat it loads without the quote of a message that is gone.
        let quotes = reply_to.is_some_and(|id| self.reply_target(id, cx).is_some());
        let reply_to = if uploads && !quotes { None } else { reply_to };
        let mentions = mentions(&entry);
        let pictures = picture_files(&entry);
        let loaded = self.load_draft(
            &entry.proposal.text,
            &mentions,
            (pictures, &entry.proposal.files, entry.proposal.gif.as_ref()),
            (
                reply_to,
                entry.proposal.subject.as_deref(),
                entry.proposal.importance,
            ),
            window,
            cx,
        );
        if loaded && !uploads {
            agent_api::resolve_proposal(&self.store(cx), &conversation_id, Outcome::Edited, cx);
        }
    }

    pub(super) fn load_draft(
        &mut self,
        text: &str,
        mentions: &[MentionInput],
        (pictures, files, gif): (
            Vec<(String, Vec<u8>)>,
            &[mcp::ProposalFile],
            Option<&store::GifRecord>,
        ),
        (reply_to, subject, importance): (Option<&str>, Option<&str>, MessageImportance),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let in_pane =
            reply_to.is_some() && self.in_feed() && self.channel_kind(cx) == ChannelKind::Threads;
        if let Some(message_id) = reply_to {
            let Some((record, _)) = self.reply_target(message_id, cx) else {
                return false;
            };
            if in_pane {
                // The pane may hold a draft of that thread: leave it alone, quotes included.
                let root_id = record.reply_to_id.unwrap_or(record.message_id);
                self.open_thread(root_id, window, cx);
                if self
                    .pane_composer(cx)
                    .is_none_or(|pane| !pane.read(cx).is_empty(cx))
                {
                    self.show_notice(&tr("proposal.composer_busy"), cx);
                    return false;
                }
            }
            // `begin_reply` still cancels an edit and restores the previous draft. Leave
            // edit mode first so a reply takeover does not mix that draft back in.
            if !self.in_feed() {
                self.composer.update(cx, |composer, cx| {
                    if composer.is_editing() {
                        composer.abandon_edit(cx);
                    }
                });
            }
            self.begin_reply(message_id, window, cx);
        } else if self.in_feed() {
            self.open_new_post(window, cx);
            self.restore_subject(subject, window, cx);
        }
        let composer = match self.reply_composer().cloned() {
            Some(reply_composer) if self.in_feed() && reply_to.is_some() => reply_composer,
            _ => match self.pane_composer(cx) {
                Some(pane) if in_pane => pane,
                _ => self.composer.clone(),
            },
        };
        let quoted = reply_to
            .and_then(|message_id| self.reply_target(message_id, cx))
            .map(|(_, preview)| preview);
        composer.update(cx, |composer, cx| {
            // A proposal answers its own message only.
            composer.retain_replies(|_| false, cx);
            if let Some(quoted) = quoted {
                composer.add_reply(quoted, cx);
            }
            // A revision is dismissed once loaded: keep it unless everything fits.
            if !composer.has_room_for_proposal(
                pictures.len() + files.len() + usize::from(gif.is_some()),
                cx,
            ) {
                return false;
            }
            let loaded = composer.load_proposal(text, mentions, pictures, window, cx);
            // A draft with files left the agent already: keep them even if a picture is missing.
            composer.add_proposal_files(files, cx);
            composer.set_importance(importance);
            if let Some(gif) = gif {
                composer.insert_remote_image(proposal_card::remote_gif(gif), window, cx);
            }
            if !loaded || !composer.save_draft_now(cx) {
                return false;
            }
            composer.focus(window, cx);
            true
        })
    }

    fn discard_proposal(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(conversation_id) = self.agents_conversation(cx) {
            agent_api::resolve_proposal(&self.store(cx), &conversation_id, Outcome::Discarded, cx);
        }
    }

    pub(super) fn accept_reaction(
        &mut self,
        message_id: &str,
        proposal_id: &str,
        emoji: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.agents_conversation(cx) else {
            return;
        };
        let in_flight = self
            .pending_reactions
            .get(message_id)
            .is_some_and(|entries| {
                entries
                    .iter()
                    .any(|(glyph, added)| *added && *glyph == reaction_glyph(emoji))
            });
        if in_flight
            || !self.reaction_proposal_is_current(&conversation_id, message_id, proposal_id, cx)
        {
            return;
        }
        let outcome = match self.change_reaction(
            message_id,
            emoji,
            ReactionChange::Add,
            Some(proposal_id.to_owned()),
            cx,
        ) {
            ReactionAttempt::Started => return,
            ReactionAttempt::Acted => ReactionOutcome::Accepted,
            ReactionAttempt::AlreadyThere | ReactionAttempt::MissingMessage => {
                ReactionOutcome::Stale
            }
            ReactionAttempt::Blocked => return,
        };
        agent_api::resolve_reaction_proposal(
            &self.store(cx),
            &conversation_id,
            message_id,
            proposal_id,
            outcome,
            cx,
        );
    }

    pub(super) fn accept_change(
        &mut self,
        message_id: &str,
        proposal_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.agents_conversation(cx) else {
            return;
        };
        let Some(proposal) = agent_api::reaction_proposals(&self.store(cx), &conversation_id, cx)
            .remove(message_id)
            .filter(|pending| pending.id == proposal_id)
        else {
            return;
        };
        let outcome = match &proposal.action {
            MessageAction::React { emoji } => {
                let emoji = emoji.clone();
                return self.accept_reaction(message_id, proposal_id, &emoji, cx);
            }
            MessageAction::Unreact { emoji } => match self.change_reaction(
                message_id,
                emoji,
                ReactionChange::Remove,
                Some(proposal_id.to_owned()),
                cx,
            ) {
                ReactionAttempt::Started | ReactionAttempt::Blocked => return,
                ReactionAttempt::Acted | ReactionAttempt::AlreadyThere => ReactionOutcome::Accepted,
                ReactionAttempt::MissingMessage => ReactionOutcome::Stale,
            },
            MessageAction::Edit { text, mentions } => {
                let Some(outgoing) = self.agent_edit(message_id, text, mentions, cx) else {
                    return self.resolve_change(
                        message_id,
                        proposal_id,
                        ReactionOutcome::Stale,
                        cx,
                    );
                };
                return self.send_edit(outgoing, Some(proposal_id.to_owned()), window, cx);
            }
            MessageAction::Delete => {
                if self.own_record(message_id, cx).is_none() {
                    ReactionOutcome::Stale
                } else {
                    self.delete(message_id, Some(proposal_id.to_owned()), cx);
                    return;
                }
            }
        };
        self.resolve_change(message_id, proposal_id, outcome, cx);
    }

    fn resolve_change(
        &self,
        message_id: &str,
        proposal_id: &str,
        outcome: ReactionOutcome,
        cx: &mut Context<Self>,
    ) {
        if let Some(conversation_id) = self.agents_conversation(cx) {
            agent_api::resolve_reaction_proposal(
                &self.store(cx),
                &conversation_id,
                message_id,
                proposal_id,
                outcome,
                cx,
            );
        }
    }

    fn reaction_proposal_is_current(
        &self,
        conversation_id: &str,
        message_id: &str,
        proposal_id: &str,
        cx: &App,
    ) -> bool {
        agent_api::reaction_proposals(&self.store(cx), conversation_id, cx)
            .get(message_id)
            .is_some_and(|pending| pending.id == proposal_id)
    }

    pub(super) fn discard_reaction(
        &mut self,
        message_id: &str,
        proposal_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(conversation_id) = self.agents_conversation(cx) {
            agent_api::resolve_reaction_proposal(
                &self.store(cx),
                &conversation_id,
                message_id,
                proposal_id,
                ReactionOutcome::Discarded,
                cx,
            );
        }
    }

    pub(super) fn refresh_reaction_pills(&mut self, cx: &App) -> HashSet<String> {
        let Some(conversation_id) = self.agents_conversation(cx) else {
            return HashSet::new();
        };
        let latest = agent_api::reaction_proposals(&self.store(cx), &conversation_id, cx);
        let mut shown = self.reaction_proposals.borrow_mut();
        let changed = latest
            .iter()
            .filter(|(message_id, proposal)| shown.get(*message_id) != Some(*proposal))
            .map(|(message_id, _)| message_id.clone())
            .chain(
                shown
                    .keys()
                    .filter(|message_id| !latest.contains_key(*message_id))
                    .cloned(),
            )
            .collect();
        *shown = latest;
        changed
    }

    pub(super) fn sync_reaction_pills(&mut self, cx: &mut Context<Self>) {
        let changed = self.refresh_reaction_pills(cx);
        if changed.is_empty() {
            return;
        }
        self.remeasure_rows_of(&changed, cx);
        cx.notify();
    }
}

/// A draft that goes out the way a typed message does, which a personal account can do too.
fn sends_as_typed(proposal: &mcp::Proposal) -> bool {
    proposal.files.is_empty() && !proposal.goes_as_it_is()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use mcp::{AgentHub, NewProposal, ProposalFile};
    use store::{ChannelRecord, ChatRecord, MemberRecord, Store, TeamRecord};
    use teams_core::{AnnouncementBanner, BannerBackground, Draft};

    use super::ConversationView;
    use crate::agent_api;
    use crate::app_state::{AppState, Mode, Selection};
    use crate::outgoing::Outgoing;

    const CHANNEL: &str = "19:reviews@thread.tacv2";

    #[gpui_kit::test]
    fn editing_files_waits_while_the_user_has_begun_a_post(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let team = TeamRecord {
            id: "team".into(),
            name: "Team".into(),
        };
        store.upsert_teams(&[team]).unwrap();
        let channel = ChannelRecord {
            id: CHANNEL.into(),
            team_id: "team".into(),
            name: "Reviews".into(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        };
        store.upsert_channels(&[channel]).unwrap();
        let (sender, _ui) = tokio::sync::mpsc::unbounded_channel();
        AgentHub::new(store.clone(), Default::default(), sender)
            .add_proposal(NewProposal {
                conversation_id: CHANNEL.into(),
                subject: Some("Release 43".into()),
                files: vec![ProposalFile {
                    name: "notes.md".into(),
                    path: None,
                    bytes: Arc::new(b"# Notes".to_vec()),
                }],
                ..Default::default()
            })
            .unwrap();
        // The demo's agent server answers from the network thread.
        cx.executor().allow_parking();
        cx.update(|cx| agent_api::init(store.clone(), true, cx));
        let (window, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.selection = Some(Selection::Channel(CHANNEL.into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.in_feed());
                view.restore_subject(Some("Code freeze"), window, cx);
                view.edit_proposal(window, cx);
                assert_eq!(view.subject.read(cx).value().as_ref(), "Code freeze");
                assert!(view.pending_proposal(cx).is_some(), "subject");
                view.restore_subject(None, window, cx);

                let announcement = |title: &str| Outgoing {
                    draft: Draft::plain(""),
                    subject: None,
                    mentions: Vec::new(),
                    replies: Vec::new(),
                    edit: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    link_preview: None,
                    importance: Default::default(),
                    banner: Some(AnnouncementBanner {
                        title: title.into(),
                        background: BannerBackground::Color(String::new()),
                    }),
                    share_in_main: false,
                    limit_replies: false,
                    cross_post_channels: Vec::new(),
                    cards: Vec::new(),
                };
                let composer = view.composer.clone();
                composer.update(cx, |composer, cx| {
                    composer.restore(&announcement("Code freeze"), window, cx)
                });
                view.edit_proposal(window, cx);
                assert!(view.pending_proposal(cx).is_some(), "headline");

                composer.update(cx, |composer, cx| {
                    composer.restore(&announcement(""), window, cx)
                });
                view.edit_proposal(window, cx);
                assert!(view.pending_proposal(cx).is_none(), "an empty post");
                assert_eq!(view.subject.read(cx).value().as_ref(), "Release 43");
                assert!(!composer.read(cx).is_empty(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_personal_account_sends_a_text_draft_and_keeps_a_scheduled_one(cx: &mut TestAppContext) {
        const CHAT: &str = "19:family@thread.v2";
        cx.update(gpui_kit::init);
        // The agent server and the send run on the network thread.
        cx.executor().allow_parking();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let chat = ChatRecord {
            id: CHAT.into(),
            kind: "group".into(),
            ..Default::default()
        };
        store.upsert_chats(std::slice::from_ref(&chat)).unwrap();
        let (sender, _ui) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), Default::default(), sender);
        hub.add_proposal(NewProposal {
            conversation_id: CHAT.into(),
            text: "See you at eight".into(),
            send_at: Some(chrono::Utc::now() + chrono::Duration::days(1)),
            ..Default::default()
        })
        .unwrap();
        cx.update(|cx| agent_api::init(store.clone(), true, cx));
        let session = crate::app_state::test_engine(store.clone())
            .remote()
            .session()
            .clone();
        let app = cx.new(|_| {
            let mut state = AppState::new(store.clone(), Mode::default());
            state.personal_session = Some(session);
            state.sidebar.chats = vec![chat];
            state.selection = Some(Selection::Chat(CHAT.into()));
            state
        });
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(!view.try_send_proposal(window, cx));
                assert!(view.pending_proposal(cx).is_some(), "the scheduled draft");
            });
            agent_api::hub(cx)
                .unwrap()
                .add_proposal(NewProposal {
                    conversation_id: CHAT.into(),
                    text: "See you at eight".into(),
                    ..Default::default()
                })
                .unwrap();
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(!view.offers_free_writing(cx));
                assert!(view.try_send_proposal(window, cx));
                assert!(view.pending_proposal(cx).is_none());
                assert_eq!(view.pending.len(), 1);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_draft_with_files_stays_on_its_card_in_a_chat_with_an_outsider(cx: &mut TestAppContext) {
        const CHAT: &str = "19:mixed@thread.v2";
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (sender, _ui) = tokio::sync::mpsc::unbounded_channel();
        AgentHub::new(store.clone(), Default::default(), sender)
            .add_proposal(NewProposal {
                conversation_id: CHAT.into(),
                text: "The report".into(),
                files: vec![ProposalFile {
                    name: "report.md".into(),
                    path: None,
                    bytes: Arc::new(b"# Report".to_vec()),
                }],
                ..Default::default()
            })
            .unwrap();
        // The demo's agent server answers from the network thread.
        cx.executor().allow_parking();
        cx.update(|cx| agent_api::init(store.clone(), true, cx));
        let app = cx.new(|_| {
            let mode = Mode {
                demo: true,
                ..Default::default()
            };
            let mut state = AppState::new(store, mode);
            state.sidebar.chats = vec![ChatRecord {
                id: CHAT.into(),
                kind: "group".into(),
                members: vec![MemberRecord {
                    user_id: Some("ann".into()),
                    display_name: "Ann".into(),
                }],
                ..Default::default()
            }];
            state.directory.external.insert("ann".into(), None);
            state.selection = Some(Selection::Chat(CHAT.into()));
            state
        });
        let (window, view) = cx.update(|cx| {
            let app = app.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| {
                view.edit_proposal(window, cx);
                assert!(view.pending_proposal(cx).is_some());
                assert!(view.composer.read(cx).is_empty(cx));
            });
            app.update(cx, |app, _| app.directory.external.clear());
            view.update(cx, |view, cx| {
                view.edit_proposal(window, cx);
                assert!(view.pending_proposal(cx).is_none());
                assert!(!view.composer.read(cx).is_empty(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_open_chat_is_drawn_again_when_an_agent_proposes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        // The demo's agent server answers from the network thread.
        cx.executor().allow_parking();
        cx.update(|cx| agent_api::init(store.clone(), true, cx));
        let shown = store.clone();
        let (_window, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(shown, mode);
                state.selection = Some(Selection::Chat("19:open@thread.v2".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        let drawn = Rc::new(Cell::new(false));
        cx.update(|cx| {
            let drawn = drawn.clone();
            cx.observe(&view, move |_, _| drawn.set(true)).detach();
            agent_api::of(&store, cx)
                .unwrap()
                .update(cx, |_, cx| cx.notify());
        });
        assert!(drawn.get());
    }

    #[gpui_kit::test]
    fn a_draft_for_the_notes_shows_only_in_the_org_of_the_agent(cx: &mut TestAppContext) {
        const NOTES: &str = "48:notes";
        cx.update(gpui_kit::init);
        let home = Arc::new(Store::open_in_memory().unwrap());
        let (sender, _ui) = tokio::sync::mpsc::unbounded_channel();
        AgentHub::new(home.clone(), Default::default(), sender)
            .add_proposal(NewProposal {
                conversation_id: NOTES.into(),
                text: "The report".into(),
                ..Default::default()
            })
            .unwrap();
        // The demo's agent server answers from the network thread.
        cx.executor().allow_parking();
        cx.update(|cx| agent_api::init(home.clone(), true, cx));
        cx.run_until_parked();
        let guest = Arc::new(Store::open_in_memory().unwrap());
        for (store, shown) in [(home.clone(), true), (guest, false)] {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.selection = Some(Selection::Chat(NOTES.into()));
                state
            });
            let (window, view) = cx.update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(app, window, cx))
                })
                .unwrap()
            });
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                view.update(cx, |view, cx| {
                    assert_eq!(view.pending_proposal(cx).is_some(), shown);
                    let card = view.render_proposal_card(false, window, cx);
                    assert_eq!(card.is_some(), shown);
                    if !shown {
                        view.discard_proposal(window, cx);
                        assert!(
                            agent_api::proposal(&home, NOTES, cx).is_some(),
                            "it stays at home"
                        );
                    }
                });
            })
            .unwrap();
        }
    }
}

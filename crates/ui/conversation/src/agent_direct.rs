use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

mod files;

use chrono::{DateTime, Utc};
use gpui_kit::*;
use mcp::{
    ForwardedFrom, MessageAction, Outcome, Proposal, ProposalMention, ReactionOutcome,
    ReactionProposal,
};
use store::{MessageImportance, MessageRecord, OutboxTarget};

use crate::agent_api::{self, ProposalEntry};
use crate::app_state::AppState;
use crate::backend::Engine;
use crate::delivery_options::{UrgentAvailability, urgent_too_many_members};
use crate::emoji;
use crate::i18n::tr;
use crate::message_actions::has_files;
use crate::notice::short_error;
use crate::outbox::{Delivered, deliver, new_outbox_id, outbox_record};
use crate::rows::{api_reaction, own_reaction_glyph, reaction_glyph, reply_excerpt};
use crate::runtime;
use crate::views::attachment_tray::Destination;
use crate::views::composer::{Outgoing, ReplyPreview};
use crate::views::proposal_card::{needs_upload, outgoing_for};

/// Sends what the agents of one account may send without a review, always with that account's own
/// connection.
pub fn install(state: Entity<AppState>, cx: &mut App) {
    let store = state.read(cx).store.clone();
    let Some(api) = agent_api::of(&store, cx) else {
        return;
    };
    load_custom_emoji(&state, cx);
    let reacting: Rc<RefCell<HashSet<String>>> = Rc::default();
    cx.observe(&api, move |_, cx| {
        load_custom_emoji(&state, cx);
        for entry in agent_api::direct_messages(&store, cx) {
            send_message(&state, entry, cx);
        }
        for reaction in agent_api::direct_reactions(&store, cx) {
            if reacting.borrow_mut().insert(reaction.id.clone()) {
                apply_change(&state, reaction, reacting.clone(), cx);
            }
        }
    })
    .detach();
}

/// In the composer the first typed colon loads the catalog; nobody types an agent's message.
fn load_custom_emoji(state: &Entity<AppState>, cx: &mut App) {
    let store = state.read(cx).store.clone();
    if agent_api::policy(&store, cx).enabled {
        state.update(cx, AppState::load_custom_emoji);
    }
}

/// Only the connection of the account itself: another one would send in the wrong name.
fn live_engine(
    state: &Entity<AppState>,
    cx: &App,
) -> Option<std::sync::Arc<crate::backend::Engine>> {
    let state = state.read(cx);
    state
        .engine
        .clone()
        .filter(|_| !state.mode.read_only && !state.mode.demo)
        .filter(|engine| Arc::ptr_eq(engine.store(), &state.store))
}

fn message(
    state: &Entity<AppState>,
    conversation_id: &str,
    message_id: &str,
    cx: &App,
) -> Option<MessageRecord> {
    state
        .read(cx)
        .store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()
        .and_then(|mut found| found.remove(message_id))
        .filter(|record| !record.deleted)
}

#[derive(Debug, PartialEq)]
struct Route {
    target: OutboxTarget,
    thread_root_id: Option<String>,
    quoted: Option<MessageRecord>,
}

fn route(in_channel: bool, target_message: Option<MessageRecord>) -> Route {
    match (in_channel, target_message) {
        (true, Some(record)) => Route {
            target: OutboxTarget::Thread,
            thread_root_id: Some(
                record
                    .reply_to_id
                    .clone()
                    .unwrap_or_else(|| record.message_id.clone()),
            ),
            quoted: record.reply_to_id.is_some().then_some(record),
        },
        (true, None) => Route {
            target: OutboxTarget::Post,
            thread_root_id: None,
            quoted: None,
        },
        (false, quoted) => Route {
            target: OutboxTarget::Flat,
            thread_root_id: None,
            quoted,
        },
    }
}

pub(crate) fn send_message(state: &Entity<AppState>, entry: ProposalEntry, cx: &mut App) -> bool {
    let store = state.read(cx).store.clone();
    let conversation_id = entry.proposal.conversation_id.clone();
    let destination = Destination::of(Some(&conversation_id), &store);
    let Some(engine) = live_engine(state, cx).filter(|_| !needs_upload(&entry, destination)) else {
        agent_api::hold_for_review(&store, &conversation_id, cx);
        return false;
    };
    if let Some(reason) = files_refusal(state.read(cx), &conversation_id, &entry.proposal.files) {
        agent_api::hold_for_review(&store, &conversation_id, cx);
        agent_api::fail_proposal(&store, &conversation_id, reason, cx);
        return false;
    }
    if let Some(reason) = urgent_refusal(state.read(cx), &entry.proposal) {
        agent_api::hold_for_review(&store, &conversation_id, cx);
        agent_api::fail_proposal(&store, &conversation_id, reason, cx);
        return false;
    }
    if let Some(from) = entry.proposal.forward.clone() {
        return forward(state, engine, entry.proposal, from, cx);
    }
    if let Some(send_at) = entry.proposal.send_at
        && send_at <= Utc::now()
    {
        agent_api::hold_for_review(&store, &conversation_id, cx);
        agent_api::fail_proposal(&store, &conversation_id, tr("base.schedule.past"), cx);
        return false;
    }
    let in_channel = destination == Destination::Channel;
    let target_message = entry
        .proposal
        .reply_to_message_id
        .as_deref()
        .and_then(|message_id| message(state, &conversation_id, message_id, cx));
    if (!entry.proposal.files.is_empty()
        || (in_channel
            && (entry.proposal.send_at.is_some() || !entry.proposal.messages.is_empty())))
        && entry.proposal.reply_to_message_id.is_some()
        && target_message.is_none()
    {
        agent_api::hold_for_review(&store, &conversation_id, cx);
        agent_api::fail_proposal(&store, &conversation_id, tr("agent_run.message_gone"), cx);
        return false;
    }
    let Route {
        target,
        thread_root_id,
        quoted,
    } = route(in_channel, target_message);
    let quote = quoted.map(|record| ReplyPreview {
        message_id: record.message_id.clone(),
        author: record
            .sender_name
            .clone()
            .unwrap_or_else(|| tr("common.unknown")),
        excerpt: reply_excerpt(&record),
    });
    let delivery = Delivery {
        id: new_outbox_id(),
        conversation_id,
        target,
        thread_root_id,
        outgoing: outgoing_for(&entry, quote, destination, &state.read(cx).custom_emoji),
    };
    if let Some(send_at) = entry.proposal.send_at {
        return schedule(state, engine, entry.proposal, delivery, send_at, cx);
    }
    agent_api::expect_delivery(&store, &entry.proposal.id, &delivery.id, cx);
    if !entry.proposal.files.is_empty() {
        files::send(state, engine, entry.proposal, delivery, cx);
        return true;
    }
    if !agent_api::take_for_sending(&store, &entry.proposal, delivery.target, cx) {
        return false;
    }
    if !entry.proposal.messages.is_empty() {
        send_batch(state, engine, entry.proposal, delivery, cx);
        return true;
    }
    if let Some(record) = delivery.record() {
        store.put_outbox(&record).ok();
    }
    deliver_queued(state, engine, delivery, cx);
    true
}

/// Why the draft's files cannot go to this conversation: the composer refuses them there too.
pub(crate) fn files_refusal(
    state: &AppState,
    conversation_id: &str,
    files: &[mcp::ProposalFile],
) -> Option<String> {
    let refused = !files.is_empty() && state.chat_has_external_member(conversation_id);
    refused.then(|| tr("attachments.files_external"))
}

/// Why an urgent draft cannot go: Teams offers Urgent only in some chats.
pub(crate) fn urgent_refusal(state: &AppState, proposal: &Proposal) -> Option<String> {
    let availability = state.urgent_availability(&proposal.conversation_id, false);
    match availability {
        _ if proposal.importance != MessageImportance::Urgent => None,
        UrgentAvailability::Available => None,
        UrgentAvailability::Disabled => Some(urgent_too_many_members()),
        UrgentAvailability::Hidden => Some(tr("proposal.no_urgent")),
    }
}

struct Delivery {
    id: String,
    conversation_id: String,
    target: OutboxTarget,
    thread_root_id: Option<String>,
    outgoing: Outgoing,
}

impl Delivery {
    fn record(&self) -> Option<store::OutboxRecord> {
        outbox_record(
            &self.id,
            &self.conversation_id,
            self.target,
            self.thread_root_id.as_deref(),
            &self.outgoing,
            Utc::now(),
        )
    }
}

pub(crate) fn delivery_result(
    result: &Result<teams_core::Result<Delivered>, tokio::sync::oneshot::error::RecvError>,
) -> mcp::DeliveryResult {
    match result {
        Ok(Ok(Delivered::Complete { message_id })) => Ok(message_id.clone()),
        Ok(Ok(Delivered::WithoutBanner)) => Ok(None),
        Ok(Err(error)) => Err(short_error(error)),
        Err(error) => Err(short_error(error)),
    }
}

/// The draft stays on its card until Teams has taken it, so a failure can be tried again.
fn schedule(
    state: &Entity<AppState>,
    engine: Arc<Engine>,
    proposal: Proposal,
    delivery: Delivery,
    send_at: DateTime<Utc>,
    cx: &mut App,
) -> bool {
    let store = engine.store().clone();
    if !agent_api::owns_store(&store, cx) {
        agent_api::hold_for_review(&store, &proposal.conversation_id, cx);
        return false;
    }
    let Some(hub) = agent_api::begin_upload(&store, &proposal, cx) else {
        return false;
    };
    if !hub.may_upload(&proposal, delivery.target) {
        agent_api::upload_failed(&store, &proposal, tr("proposal.needs_review"), cx);
        return false;
    }
    agent_api::expect_delivery(&store, &proposal.id, &delivery.id, cx);
    let Delivery {
        id: delivery_id,
        conversation_id,
        target,
        thread_root_id,
        outgoing,
    } = delivery;
    let html = outgoing.html();
    let mentions = outgoing.mentions;
    let quoted_ids: Vec<String> = (outgoing.replies.into_iter())
        .map(|reply| reply.message_id)
        .collect();
    let receiver = runtime::spawn({
        let engine = engine.clone();
        async move {
            engine
                .schedule_message_with_extras(
                    &conversation_id,
                    thread_root_id.as_deref(),
                    &html,
                    &mentions,
                    teams_core::ScheduledExtras {
                        quoted_ids: &quoted_ids,
                        ..Default::default()
                    },
                    send_at,
                )
                .await
        }
    });
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let result = match receiver.await {
            Ok(Ok((draft, _))) => Ok(draft),
            Ok(Err(error)) => Err(short_error(&error)),
            Err(error) => Err(short_error(&error)),
        };
        cx.update(|cx| match result {
            // The right to write without a review may have ended during the request.
            Ok(draft) if !hub.may_upload(&proposal, target) => {
                cancel(&state, engine, draft, cx);
                agent_api::upload_failed(&store, &proposal, tr("proposal.needs_review"), cx);
            }
            Ok(draft) if agent_api::take_sent(&store, &proposal, cx) => {
                state
                    .update(cx, |state, cx| state.scheduled_upserted(draft, cx))
                    .ok();
                agent_api::settle_delivery(&store, &delivery_id, Ok(None), cx);
            }
            // Discarded while the request was on its way.
            Ok(draft) => cancel(&state, engine, draft, cx),
            Err(reason) => agent_api::upload_failed(&store, &proposal, reason, cx),
        });
    })
    .detach();
    true
}

/// Like `schedule`: the draft stays on its card until Teams has taken it.
fn forward(
    state: &Entity<AppState>,
    engine: Arc<Engine>,
    proposal: Proposal,
    from: ForwardedFrom,
    cx: &mut App,
) -> bool {
    let store = engine.store().clone();
    let target_id = proposal.conversation_id.clone();
    let refused = match message(state, &from.conversation_id, &from.message_id, cx) {
        None => Some("agent_run.message_gone"),
        Some(record) => (has_files(&record) && state.read(cx).chat_has_external_member(&target_id))
            .then_some("forward.files_outside"),
    };
    if let Some(reason) = refused {
        agent_api::hold_for_review(&store, &target_id, cx);
        agent_api::fail_proposal(&store, &target_id, tr(reason), cx);
        return false;
    }
    if !agent_api::owns_store(&store, cx) {
        agent_api::hold_for_review(&store, &target_id, cx);
        return false;
    }
    let Some(hub) = agent_api::begin_upload(&store, &proposal, cx) else {
        return false;
    };
    if !hub.may_upload(&proposal, OutboxTarget::Flat) {
        agent_api::upload_failed(&store, &proposal, tr("proposal.needs_review"), cx);
        return false;
    }
    let delivery_id = new_outbox_id();
    agent_api::expect_delivery(&store, &proposal.id, &delivery_id, cx);
    let comment = proposal.text.clone();
    let receiver = runtime::spawn(async move {
        engine
            .forward_messages(
                &from.conversation_id,
                &target_id,
                &[from.message_id],
                &comment,
            )
            .await
    });
    cx.spawn(async move |cx| {
        let result = match receiver.await {
            Ok(Ok(sent)) => Ok(sent.message_id),
            Ok(Err(error)) => Err(short_error(&error)),
            Err(error) => Err(short_error(&error)),
        };
        cx.update(|cx| match result {
            Ok(message_id) => {
                agent_api::take_sent(&store, &proposal, cx);
                let message_id = Some(message_id).filter(|id| !id.is_empty());
                agent_api::settle_delivery(&store, &delivery_id, Ok(message_id), cx);
            }
            Err(reason) => agent_api::upload_failed(&store, &proposal, reason, cx),
        });
    })
    .detach();
    true
}

const NAMING_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// When this fails too, the message shows in the conversation, where the user can delete it.
fn cancel(
    state: &WeakEntity<AppState>,
    engine: Arc<Engine>,
    draft: teams_core::ScheduledDraft,
    cx: &mut App,
) {
    let (draft_id, client_id) = (draft.id.clone(), draft.client_message_id.clone());
    let receiver = runtime::spawn(async move {
        // Teams sometimes names a new draft only after a while.
        let draft_id = if draft_id.is_empty() {
            tokio::time::sleep(NAMING_WAIT).await;
            let known = engine.scheduled_messages().await?.into_iter();
            known
                .filter(|known| known.client_message_id == client_id)
                .map(|known| known.id)
                .next()
                .ok_or(teams_core::Error::UnknownConversation(client_id))?
        } else {
            draft_id
        };
        engine.cancel_scheduled(&draft_id).await
    });
    let state = state.clone();
    cx.spawn(async move |cx| {
        if !matches!(receiver.await, Ok(Ok(()))) {
            state
                .update(cx, |state, cx| state.scheduled_upserted(draft, cx))
                .ok();
        }
    })
    .detach();
}

fn typing_pause(text: &str) -> std::time::Duration {
    let chars = text.chars().count() as u64;
    std::time::Duration::from_millis((800 + chars * 35).clamp(800, 4500))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HoldReason {
    Typing(String),
    Reply,
    AccessEnded,
}

impl HoldReason {
    fn notice(&self, held_count: usize) -> String {
        let count = held_count.to_string();
        match self {
            Self::Typing(name) => crate::i18n::tr_with(
                "proposal.batch_held_typing",
                &[("count", &count), ("name", name)],
            ),
            Self::Reply => crate::i18n::tr_with("proposal.batch_held_reply", &[("count", &count)]),
            Self::AccessEnded => {
                crate::i18n::tr_with("proposal.batch_held_access", &[("count", &count)])
            }
        }
    }

    fn event_reason(&self) -> String {
        match self {
            Self::Typing(_) | Self::Reply => "interrupted".to_owned(),
            Self::AccessEnded => "access_ended".to_owned(),
        }
    }
}

fn interrupted_by_other(
    state: &WeakEntity<AppState>,
    conversation_id: &str,
    thread_root_id: Option<&str>,
    started_at: chrono::DateTime<Utc>,
    me: Option<&str>,
    cx: &App,
) -> Option<HoldReason> {
    let state = state.upgrade()?;
    let state = state.read(cx);
    if thread_root_id.is_none() {
        let typers = state.typing.names(conversation_id);
        if let Some(first) = typers.first() {
            return Some(HoldReason::Typing(first.clone()));
        }
    }
    let me = me?;
    // Asked several times a second: a whole thread is read only when something new is there.
    state
        .store
        .first_message_after_from_others(conversation_id, Some(started_at), me)
        .ok()
        .flatten()?;
    if let Some(root_id) = thread_root_id {
        let interrupted = state
            .store
            .thread_messages(conversation_id, root_id)
            .ok()
            .is_some_and(|messages| {
                messages.into_iter().any(|msg| {
                    !msg.deleted
                        && msg.created_at > started_at
                        && msg.sender_id.as_deref() != Some(me)
                })
            });
        return interrupted.then_some(HoldReason::Reply);
    }
    Some(HoldReason::Reply)
}

fn latest_timestamp(
    store: &store::Store,
    conversation_id: &str,
    thread_root_id: Option<&str>,
) -> chrono::DateTime<Utc> {
    if let Some(root_id) = thread_root_id {
        return store
            .thread_messages(conversation_id, root_id)
            .ok()
            .and_then(|messages| messages.into_iter().map(|msg| msg.created_at).max())
            .unwrap_or_else(Utc::now);
    }
    store
        .newest_message_at(conversation_id)
        .ok()
        .flatten()
        .unwrap_or_else(Utc::now)
}

/// The mentions of one message of the batch, in the order of its text: they are matched one after
/// the other. `mentions` are those of all messages together.
fn filter_mentions(
    mentions: &[teams_core::MentionInput],
    text: &str,
) -> Vec<teams_core::MentionInput> {
    let mut placed: Vec<(usize, &teams_core::MentionInput)> = Vec::new();
    // The longest name first: "@Ann Lee" is not also a mention of Ann.
    let mut by_length: Vec<&teams_core::MentionInput> = mentions.iter().collect();
    by_length.sort_by_key(|mention| std::cmp::Reverse(mention.text.len()));
    for mention in by_length {
        let free = mcp::mentioned_at(text, &mention.text)
            .into_iter()
            .find(|at| placed.iter().all(|(taken, _)| taken != at));
        placed.extend(free.map(|at| (at, mention)));
    }
    placed.sort_by_key(|(at, _)| *at);
    placed.into_iter().map(|(_, it)| it.clone()).collect()
}

fn send_batch(
    state: &Entity<AppState>,
    engine: Arc<Engine>,
    proposal: Proposal,
    delivery: Delivery,
    cx: &mut App,
) {
    let Delivery {
        id: delivery_id,
        conversation_id,
        target,
        thread_root_id,
        outgoing,
    } = delivery;
    let store = engine.store().clone();
    let started_at = latest_timestamp(&store, &conversation_id, thread_root_id.as_deref());
    let me = engine.me().map(|person| person.user_id);
    let custom_emoji = state.read(cx).custom_emoji.clone();
    let weak_state = state.downgrade();
    let messages = proposal.messages.clone();
    let base_mentions = outgoing.mentions;
    let first_replies = outgoing.replies;

    cx.spawn(async move |cx| {
        let mut sent = Vec::new();
        let mut last_message_id = None;
        let mut reason = None;
        let mut hold_notice: Option<HoldReason> = None;

        for (index, text) in messages.iter().enumerate() {
            // The first one goes at once, like any accepted draft.
            if index > 0 {
                let can_continue =
                    cx.update(|cx| agent_api::may_continue_direct(&store, &proposal, target, cx));
                if !can_continue {
                    let hold = HoldReason::AccessEnded;
                    reason = Some(hold.event_reason());
                    hold_notice = Some(hold);
                    break;
                }
                if let Some(hold) = cx.update(|cx| {
                    interrupted_by_other(
                        &weak_state,
                        &conversation_id,
                        thread_root_id.as_deref(),
                        started_at,
                        me.as_deref(),
                        cx,
                    )
                }) {
                    reason = Some(hold.event_reason());
                    hold_notice = Some(hold);
                    break;
                }

                let typing_engine = engine.clone();
                let typing_conv = conversation_id.clone();
                let typing_root = thread_root_id.clone();
                let _ = runtime::spawn(async move {
                    typing_engine
                        .send_typing(&typing_conv, typing_root.as_deref())
                        .await
                })
                .await;

                let pause = typing_pause(text);
                let tick = std::time::Duration::from_millis(200);
                let mut elapsed = std::time::Duration::ZERO;
                let mut paused_by_other: Option<HoldReason> = None;
                while elapsed < pause {
                    let step = tick.min(pause - elapsed);
                    cx.background_executor().timer(step).await;
                    elapsed += step;
                    let can_continue = cx
                        .update(|cx| agent_api::may_continue_direct(&store, &proposal, target, cx));
                    if !can_continue {
                        paused_by_other = Some(HoldReason::AccessEnded);
                        break;
                    }
                    if let Some(hold) = cx.update(|cx| {
                        interrupted_by_other(
                            &weak_state,
                            &conversation_id,
                            thread_root_id.as_deref(),
                            started_at,
                            me.as_deref(),
                            cx,
                        )
                    }) {
                        paused_by_other = Some(hold);
                        break;
                    }
                }
                if let Some(hold) = paused_by_other {
                    reason = Some(hold.event_reason());
                    hold_notice = Some(hold);
                    break;
                }
            }

            let msg_outgoing = Outgoing {
                banner: None,
                draft: emoji::draft_from_markdown(text, &custom_emoji),
                subject: None,
                mentions: filter_mentions(&base_mentions, text),
                replies: if index == 0 {
                    first_replies.clone()
                } else {
                    Vec::new()
                },
                edit: None,
                images: Vec::new(),
                files: Vec::new(),
                link_preview: None,
                importance: Default::default(),
                share_in_main: false,
                limit_replies: false,
                cross_post_channels: Vec::new(),
                cards: Vec::new(),
            };
            let msg_delivery = Delivery {
                id: new_outbox_id(),
                conversation_id: conversation_id.clone(),
                target,
                thread_root_id: thread_root_id.clone(),
                outgoing: msg_outgoing.clone(),
            };
            if let Some(record) = msg_delivery.record() {
                store.put_outbox(&record).ok();
                cx.update(|cx| {
                    if let Some(state) = weak_state.upgrade() {
                        state.update(cx, |state, cx| {
                            state.outbox_changed(conversation_id.clone(), cx);
                        });
                    }
                });
            }

            let send_engine = engine.clone();
            let send_conv = conversation_id.clone();
            let send_root = thread_root_id.clone();
            let send_id = msg_delivery.id.clone();
            let result = runtime::spawn(async move {
                deliver(
                    &send_engine,
                    &send_id,
                    &send_conv,
                    target,
                    send_root.as_deref(),
                    &msg_outgoing,
                )
                .await
            })
            .await;
            match delivery_result(&result) {
                Ok(message_id) => {
                    store.delete_outbox(&msg_delivery.id).ok();
                    cx.update(|cx| {
                        if let Some(state) = weak_state.upgrade() {
                            state.update(cx, |state, cx| {
                                state.outbox_changed(conversation_id.clone(), cx);
                            });
                        }
                    });
                    sent.push(text.clone());
                    if message_id.is_some() {
                        last_message_id = message_id;
                    }
                }
                Err(error) => {
                    store.mark_outbox_failed(&msg_delivery.id, &error).ok();
                    cx.update(|cx| {
                        if let Some(state) = weak_state.upgrade() {
                            state.update(cx, |state, cx| {
                                state.outbox_changed(conversation_id.clone(), cx);
                            });
                        }
                    });
                    reason = Some(error);
                    break;
                }
            }
        }

        let held: Vec<String> = messages.into_iter().skip(sent.len()).collect();
        let held_count = held.len();
        let delivery = if sent.is_empty() {
            Err(reason.clone().unwrap_or_else(|| "interrupted".to_owned()))
        } else {
            Ok(last_message_id)
        };
        let _ = cx.update(|cx| {
            if held_count > 0
                && let Some(hold) = hold_notice
                && let Some(state) = weak_state.upgrade()
            {
                agent_api::notices::raise(&state, hold.notice(held_count), None, None, cx);
            }
            agent_api::report_message_batch(
                &store,
                &proposal.id,
                &conversation_id,
                sent,
                held,
                reason,
                cx,
            );
            agent_api::settle_delivery(&store, &delivery_id, delivery, cx);
        });
    })
    .detach();
}

fn deliver_queued(state: &Entity<AppState>, engine: Arc<Engine>, delivery: Delivery, cx: &mut App) {
    let Delivery {
        id: outbox_id,
        conversation_id,
        target,
        thread_root_id,
        outgoing,
    } = delivery;
    let store = engine.store().clone();
    state.update(cx, |state, cx| {
        state.outbox_changed(conversation_id.clone(), cx)
    });
    let receiver = runtime::spawn({
        let conversation_id = conversation_id.clone();
        let outbox_id = outbox_id.clone();
        async move {
            deliver(
                &engine,
                &outbox_id,
                &conversation_id,
                target,
                thread_root_id.as_deref(),
                &outgoing,
            )
            .await
        }
    });
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let result = receiver.await;
        cx.update(|cx| {
            agent_api::settle_delivery(&store, &outbox_id, delivery_result(&result), cx)
        });
        let failure = match result {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(short_error(&error)),
            Err(error) => Some(short_error(&error)),
        };
        let conversation_id = store
            .outbox_conversation(&outbox_id)
            .ok()
            .flatten()
            .unwrap_or(conversation_id);
        match failure {
            None => store.delete_outbox(&outbox_id).ok(),
            Some(error) => store.mark_outbox_failed(&outbox_id, &error).ok(),
        };
        state
            .update(cx, |state, cx| state.outbox_changed(conversation_id, cx))
            .ok();
    })
    .detach();
}

fn apply_change(
    state: &Entity<AppState>,
    reaction: ReactionProposal,
    reacting: Rc<RefCell<HashSet<String>>>,
    cx: &mut App,
) {
    let (conversation_id, message_id) = (
        reaction.conversation_id.clone(),
        reaction.message_id.clone(),
    );
    let store = state.read(cx).store.clone();
    let Some(engine) = live_engine(state, cx) else {
        agent_api::hold_reaction_for_review(&store, &conversation_id, &message_id, cx);
        reacting.borrow_mut().remove(&reaction.id);
        return;
    };
    let Ok(mut records) = store.messages_by_id(&conversation_id, std::slice::from_ref(&message_id))
    else {
        agent_api::hold_reaction_for_review(&store, &conversation_id, &message_id, cx);
        reacting.borrow_mut().remove(&reaction.id);
        return;
    };
    let record = records.remove(&message_id);
    let Some(record) =
        record.filter(|record| !record.deleted || matches!(reaction.action, MessageAction::Delete))
    else {
        agent_api::resolve_reaction_proposal(
            &store,
            &conversation_id,
            &message_id,
            &reaction.id,
            ReactionOutcome::Stale,
            cx,
        );
        reacting.borrow_mut().remove(&reaction.id);
        return;
    };
    if record.deleted {
        agent_api::resolve_reaction_proposal(
            &store,
            &conversation_id,
            &message_id,
            &reaction.id,
            ReactionOutcome::Accepted,
            cx,
        );
        reacting.borrow_mut().remove(&reaction.id);
        return;
    }
    let removal = if let MessageAction::Unreact { emoji } = &reaction.action {
        let Some(me) = crate::data::me(&store) else {
            agent_api::hold_reaction_for_review(&store, &conversation_id, &message_id, cx);
            reacting.borrow_mut().remove(&reaction.id);
            return;
        };
        own_reaction_glyph(&teams_core::reactions(&record), emoji, Some(&me.user_id))
    } else {
        None
    };
    if !agent_api::begin_direct_reaction_execution(&store, &reaction.id, cx) {
        reacting.borrow_mut().remove(&reaction.id);
        return;
    }
    let is_delete = matches!(reaction.action, MessageAction::Delete);
    if is_delete
        && !state.update(cx, |state, _| {
            state
                .restorable_deletes
                .begin(&state.store, &conversation_id, &message_id)
        })
    {
        agent_api::release_reaction_execution(&store, &reaction.id, cx);
        agent_api::hold_reaction_for_review(&store, &conversation_id, &message_id, cx);
        reacting.borrow_mut().remove(&reaction.id);
        return;
    }
    let custom_emoji = state.read(cx).custom_emoji.clone();
    let receiver = runtime::spawn({
        let (conversation_id, message_id) = (conversation_id.clone(), message_id.clone());
        let action = reaction.action.clone();
        async move {
            match action {
                MessageAction::React { emoji } => {
                    engine
                        .set_reaction(
                            &conversation_id,
                            &message_id,
                            &api_reaction(&reaction_glyph(&emoji)),
                        )
                        .await
                }
                MessageAction::Unreact { .. } => match removal {
                    Some(glyph) => {
                        engine
                            .unset_reaction(&conversation_id, &message_id, &api_reaction(&glyph))
                            .await
                    }
                    None => Ok(()),
                },
                MessageAction::Delete => {
                    engine
                        .soft_delete_confirmed(&conversation_id, &message_id)
                        .await
                }
                MessageAction::Edit { text, mentions } => {
                    let (html, mentions) = direct_edit(&text, &mentions, &custom_emoji);
                    engine
                        .edit_post_confirmed(&conversation_id, &message_id, &html, &mentions, None)
                        .await
                }
            }
        }
    });
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let done = matches!(receiver.await, Ok(Ok(())));
        cx.update(|cx| {
            if is_delete {
                state
                    .update(cx, |state, _| {
                        state.restorable_deletes.finish(
                            &state.store,
                            &conversation_id,
                            &message_id,
                            done,
                        );
                    })
                    .ok();
            }
            if done {
                agent_api::resolve_reaction_proposal(
                    &store,
                    &conversation_id,
                    &message_id,
                    &reaction.id,
                    ReactionOutcome::Accepted,
                    cx,
                );
            } else {
                agent_api::release_reaction_execution(&store, &reaction.id, cx);
                agent_api::hold_reaction_for_review(&store, &conversation_id, &message_id, cx);
            }
            reacting.borrow_mut().remove(&reaction.id);
        });
    })
    .detach();
}

fn direct_edit(
    text: &str,
    mentions: &[ProposalMention],
    custom_emoji: &[String],
) -> (String, Vec<teams_core::MentionInput>) {
    let mentions: Vec<teams_core::MentionInput> = mentions
        .iter()
        .map(|mention| teams_core::MentionInput::user(&mention.user_id, &mention.name))
        .collect();
    let html = Outgoing {
        banner: None,
        draft: emoji::draft_from_markdown(text, custom_emoji),
        subject: None,
        mentions: mentions.clone(),
        replies: Vec::new(),
        edit: None,
        images: Vec::new(),
        files: Vec::new(),
        link_preview: None,
        importance: Default::default(),
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    }
    .html();
    (html, mentions)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::{ChatRecord, MemberRecord, MessageRecord, OutboxTarget, Store};

    use super::{Route, direct_edit, files_refusal, live_engine, route, send_message};
    use crate::agent_api::{self, ProposalEntry};
    use crate::app_state::{AppState, Mode};
    use crate::views::proposal_parts::sample_entry;

    fn record(message_id: &str, reply_to_id: Option<&str>) -> MessageRecord {
        MessageRecord {
            message_id: message_id.to_owned(),
            reply_to_id: reply_to_id.map(str::to_owned),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn emoji_codes_of_a_direct_edit_are_saved_as_emoji() {
        let custom = ["team-party;demo-party".to_owned()];
        let (html, _) = direct_edit("now :team-party: :smile:", &[], &custom);
        assert!(html.contains("itemid=\"team-party;demo-party\""), "{html}");
        assert!(!html.contains(":smile:"), "{html}");
    }

    #[test]
    fn chats_quote_and_channels_answer_in_the_thread() {
        let chat = route(false, Some(record("m1", None)));
        assert_eq!(
            (chat.target, chat.quoted.map(|quoted| quoted.message_id)),
            (OutboxTarget::Flat, Some("m1".to_owned()))
        );
        assert_eq!(
            route(true, None),
            Route {
                target: OutboxTarget::Post,
                thread_root_id: None,
                quoted: None
            }
        );
        let to_post = route(true, Some(record("root", None)));
        assert_eq!(
            (
                to_post.target,
                to_post.thread_root_id.as_deref(),
                to_post.quoted
            ),
            (OutboxTarget::Thread, Some("root"), None)
        );
        let to_reply = route(true, Some(record("r2", Some("root"))));
        assert_eq!(to_reply.thread_root_id.as_deref(), Some("root"));
        assert_eq!(
            to_reply.quoted.map(|quoted| quoted.message_id).as_deref(),
            Some("r2")
        );
    }

    #[test]
    fn files_are_refused_in_a_chat_with_an_outsider() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, Mode::default());
        state.sidebar.chats = vec![ChatRecord {
            id: "mixed".into(),
            kind: "meeting".into(),
            members: vec![MemberRecord {
                user_id: Some("ann".into()),
                display_name: "Ann".into(),
            }],
            ..Default::default()
        }];
        state.directory.external.insert("ann".into(), None);

        let refusal = |state: &AppState, entry: &ProposalEntry| {
            let proposal = &entry.proposal;
            files_refusal(state, &proposal.conversation_id, &proposal.files)
        };
        let mut entry = sample_entry("report", &[], &[]);
        entry.proposal.conversation_id = "mixed".into();
        assert_eq!(refusal(&state, &entry), None);
        entry.proposal.files = vec![mcp::ProposalFile {
            name: "report.pdf".into(),
            path: None,
            bytes: Arc::new(b"%PDF".to_vec()),
        }];
        assert_eq!(
            refusal(&state, &entry),
            Some(crate::i18n::tr("attachments.files_external"))
        );
        entry.proposal.conversation_id = "own".into();
        assert_eq!(refusal(&state, &entry), None);
    }

    #[test]
    fn typing_pause_grows_with_message_length_and_clamps() {
        let short = super::typing_pause("hi");
        let medium = super::typing_pause(&"a".repeat(50));
        let long = super::typing_pause(&"a".repeat(500));
        assert!(short < medium);
        assert!(medium < long);
        assert_eq!(long, std::time::Duration::from_millis(4500));
    }

    #[test]
    fn a_short_name_is_found_behind_a_longer_one_that_starts_like_it() {
        let ann = teams_core::MentionInput::user("u1", "Ann");
        let ann_lee = teams_core::MentionInput::user("u2", "Ann Lee");
        let mentions = [ann, ann_lee];
        let names = |text: &str| -> Vec<String> {
            let found = super::filter_mentions(&mentions, text);
            found.into_iter().map(|mention| mention.text).collect()
        };
        assert_eq!(names("@Ann Lee and @Ann"), ["Ann Lee", "Ann"]);
        assert_eq!(names("@Ann and @Ann Lee"), ["Ann", "Ann Lee"]);
        assert_eq!(names("@Ann Lee only"), ["Ann Lee"]);
    }

    #[test]
    fn filter_mentions_uses_whole_word_case_insensitive_boundaries() {
        let ann = teams_core::MentionInput::user("u1", "Ann");
        let anna = teams_core::MentionInput::user("u2", "Anna");
        let mentions = [ann.clone(), anna.clone()];
        let only_anna = super::filter_mentions(&mentions, "Hello @Anna!");
        assert_eq!(only_anna.len(), 1);
        assert_eq!(only_anna[0].text, "Anna");

        let lower_ann = super::filter_mentions(&mentions, "Hi @ann, see this");
        assert_eq!(lower_ann.len(), 1);
        assert_eq!(lower_ann[0].text, "Ann");
    }

    #[test]
    fn each_message_of_a_batch_has_its_mentions_in_the_order_of_its_text() {
        let named = |names: &[&str]| -> Vec<_> {
            let input = |name: &&str| teams_core::MentionInput::user(*name, *name);
            names.iter().map(input).collect()
        };
        let texts = |mentions: &[&str], text: &str| -> Vec<String> {
            let found = super::filter_mentions(&named(mentions), text);
            found.into_iter().map(|mention| mention.text).collect()
        };
        assert_eq!(texts(&["Ann", "Bob"], "@Bob then @Ann"), ["Bob", "Ann"]);
        // Named once in each of two messages.
        assert_eq!(texts(&["Ann", "Bob", "Ann"], "@Ann again"), ["Ann"]);
        assert_eq!(texts(&["Ann", "Ann"], "@Ann and @Ann"), ["Ann", "Ann"]);
        assert_eq!(texts(&["Ann", "Ann Lee"], "Hi @Ann Lee"), ["Ann Lee"]);
    }

    #[gpui_kit::test]
    fn interrupted_by_other_respects_channel_threads_and_typing(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let t0 = chrono::Utc::now() - chrono::Duration::seconds(10);
        store
            .upsert_messages(&[
                MessageRecord {
                    conversation_id: "ch1".to_owned(),
                    message_id: "root1".to_owned(),
                    sender_id: Some("other".to_owned()),
                    created_at: t0,
                    body_html: "<p>root</p>".to_owned(),
                    ..MessageRecord::default()
                },
                MessageRecord {
                    conversation_id: "ch1".to_owned(),
                    message_id: "other_thread".to_owned(),
                    sender_id: Some("other".to_owned()),
                    created_at: t0 + chrono::Duration::seconds(5),
                    body_html: "<p>unrelated</p>".to_owned(),
                    ..MessageRecord::default()
                },
            ])
            .unwrap();
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let weak = app.downgrade();
        cx.update(|cx| {
            // Unrelated channel thread post does NOT interrupt thread root1.
            assert!(
                super::interrupted_by_other(&weak, "ch1", Some("root1"), t0, Some("me"), cx)
                    .is_none()
            );
            // A reply in thread root1 DOES interrupt.
            store
                .upsert_messages(&[MessageRecord {
                    conversation_id: "ch1".to_owned(),
                    message_id: "reply1".to_owned(),
                    reply_to_id: Some("root1".to_owned()),
                    sender_id: Some("other".to_owned()),
                    created_at: t0 + chrono::Duration::seconds(6),
                    body_html: "<p>reply</p>".to_owned(),
                    ..MessageRecord::default()
                }])
                .unwrap();
            assert_eq!(
                super::interrupted_by_other(&weak, "ch1", Some("root1"), t0, Some("me"), cx),
                Some(super::HoldReason::Reply)
            );
            // Chat typing interrupts when thread_root_id is None.
            app.update(cx, |state, _| {
                state.typing.start(
                    "chat1",
                    "u1",
                    "Ada",
                    std::time::Instant::now(),
                    chrono::Utc::now(),
                );
            });
            assert_eq!(
                super::interrupted_by_other(&weak, "chat1", None, t0, Some("me"), cx),
                Some(super::HoldReason::Typing("Ada".to_owned()))
            );
        });
    }

    /// Agents of an account write in its name, whatever else is loaded.
    #[gpui_kit::test]
    fn the_connection_of_another_account_sends_nothing(cx: &mut TestAppContext) {
        const NOTES: &str = "48:notes";
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let stores = [(); 2].map(|()| Arc::new(Store::open_in_memory().unwrap()));
        let [first, second] = stores.clone();
        cx.update(|cx| {
            for store in &stores {
                agent_api::init(store.clone(), false, cx);
            }
            let app = cx.new(|_| {
                let mut state = AppState::new(second.clone(), Mode::default());
                state.engine = Some(crate::app_state::test_engine(first.clone()));
                state
            });
            assert!(live_engine(&app, cx).is_none());
            let mut entry = sample_entry("in the wrong name", &[], &[]);
            entry.proposal.conversation_id = NOTES.into();
            assert!(!send_message(&app, entry.clone(), cx));
            app.update(cx, |state, _| {
                state.engine = Some(crate::app_state::test_engine(second.clone()));
            });
            let waiting = |store: &Arc<Store>| store.outbox_for_conversation(NOTES).unwrap().len();
            assert_eq!(stores.each_ref().map(waiting), [0, 0]);
            assert!(send_message(&app, entry, cx), "by its own connection");
            assert_eq!(stores.each_ref().map(waiting), [0, 1]);
        });
    }
}

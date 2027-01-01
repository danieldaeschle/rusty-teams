use std::rc::Rc;

use chrono::{DateTime, Utc};
use gpui_kit::*;
use teams_core::ScheduledDraft;
use uuid::Uuid;

use super::{ConversationView, HoverSlot, ViewMode};
use crate::backend::Engine;
use crate::notice::{short_error, truncated};
use crate::rows::{Delivery, MessageRow, ScheduledState};
use crate::runtime;
use crate::scheduled_rows::{
    draft_id_of, draft_key, scheduled_feed_rows, scheduled_key, scheduled_outgoing, scheduled_rows,
};
use crate::views::composer::{Composer, EditPreview, Outgoing, ReplyPreview};

use crate::views::message_actions::Action;
use crate::views::message_row::{DeliveryActions, RowAction};
use crate::views::scheduled_toolbar::ScheduledMenu;
use crate::views::toolbar_placement::HoverChange;
use std::sync::Arc;

const EXCERPT_CHARS: usize = 140;

enum Changed {
    Updated(ScheduledDraft),
    Deleted,
}

#[derive(Clone)]
pub(super) enum ScheduledAction {
    Update(Box<Outgoing>),
    SendNow,
    Delete,
}

pub(super) struct ScheduledFailure {
    draft_id: String,
    action: ScheduledAction,
}

pub(super) struct ScheduledRowActions {
    pub delivery: DeliveryActions,
    pub menu: Option<ScheduledMenu>,
    pub hovered: HoverChange,
}

/// Teams takes no draft without a body, also when it only has files.
fn scheduled_html(outgoing: &Outgoing) -> String {
    let html = outgoing.html();
    if html.is_empty() {
        "<p></p>".to_owned()
    } else {
        html
    }
}

fn demo_content(
    html: &str,
    mentions: &[teams_core::MentionInput],
    replies: &[ReplyPreview],
    files: &[teams_core::FileReference],
) -> (String, serde_json::Value) {
    let quote_html: String = replies
        .iter()
        .map(|reply| {
            teams_core::quote_html(&teams_core::QuoteInfo {
                message_id: reply.message_id.clone(),
                preview: reply.excerpt.clone(),
                sender_name: (!reply.author.is_empty()).then(|| reply.author.clone()),
            })
        })
        .collect();
    let (body, mut properties) =
        teams_core::compose_content_with_files(html, mentions, Default::default(), files)
            .map_or_else(
                || (html.to_owned(), serde_json::json!({})),
                |content| (content.html, content.properties),
            );
    if !replies.is_empty() {
        let qtd: Vec<_> = replies
            .iter()
            .map(|reply| serde_json::json!({"messageId": reply.message_id}))
            .collect();
        properties["qtdMsgs"] =
            serde_json::Value::String(serde_json::Value::Array(qtd).to_string());
    }
    (format!("{quote_html}{body}"), properties)
}

fn demo_draft(
    inner_thread_id: &str,
    html: &str,
    mentions: &[teams_core::MentionInput],
    replies: &[ReplyPreview],
    files: &[teams_core::FileReference],
    send_at: DateTime<Utc>,
) -> ScheduledDraft {
    let (html, properties) = demo_content(html, mentions, replies, files);
    ScheduledDraft {
        id: Uuid::new_v4().to_string(),
        client_message_id: Uuid::new_v4().to_string(),
        inner_thread_id: inner_thread_id.to_owned(),
        send_at,
        html,
        properties,
        delivery_state: None,
    }
}

impl ConversationView {
    fn scheduled_thread_id(&self) -> Option<String> {
        let current = self.current.as_ref()?;
        let conversation_id = current.selection.conversation_id();
        Some(match &current.mode {
            ViewMode::Thread(root_id) => format!("{conversation_id};messageid={root_id}"),
            _ => conversation_id.to_owned(),
        })
    }

    pub(super) fn scheduled_rows(&self, my_user_id: Option<&str>, cx: &App) -> Vec<MessageRow> {
        let (Some(inner_thread_id), Some(conversation_id)) =
            (self.scheduled_thread_id(), self.conversation_id())
        else {
            return Vec::new();
        };
        let state = self.app.read(cx);
        let drafts = &state.scheduled;
        let change_failed = |draft_id: &str| {
            let failure = self.scheduled_failure.as_ref();
            failure.is_some_and(|failure| failure.draft_id == draft_id)
                || state.failed_edits.scheduled(draft_id).is_some()
        };
        if self.in_feed() {
            return scheduled_feed_rows(
                drafts,
                &conversation_id,
                my_user_id,
                Utc::now(),
                change_failed,
            );
        }
        scheduled_rows(
            drafts,
            &inner_thread_id,
            &conversation_id,
            my_user_id,
            Utc::now(),
            change_failed,
        )
    }

    fn scheduled_draft(&self, draft_id: &str, cx: &App) -> Option<ScheduledDraft> {
        self.app
            .read(cx)
            .scheduled
            .iter()
            .find(|draft| draft_key(draft) == draft_id)
            .cloned()
    }

    fn scheduled_engine(&mut self, cx: &mut Context<Self>) -> Option<Arc<Engine>> {
        let state = self.app.read(cx);
        let engine = state.engine.clone().filter(|_| !state.mode.read_only);
        if engine.is_none() {
            self.notice = Some(crate::i18n::tr(
                "conversation.notice.read_only_nothing_changed",
            ));
            cx.notify();
        }
        engine
    }

    pub(super) fn schedule(
        &mut self,
        outgoing: Outgoing,
        send_at: DateTime<Utc>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(inner_thread_id) = self.scheduled_thread_id() else {
            return;
        };
        let thread_root_id = match self.current.as_ref().map(|current| &current.mode) {
            Some(ViewMode::Thread(root_id)) => Some(root_id.clone()),
            _ => None,
        };
        let composer = self.composer.clone();
        self.schedule_with_target(
            inner_thread_id,
            thread_root_id,
            outgoing,
            send_at,
            composer,
            false,
            window,
            cx,
        );
    }

    pub(super) fn schedule_in_thread(
        &mut self,
        root_id: String,
        outgoing: Outgoing,
        send_at: DateTime<Utc>,
        composer: Entity<Composer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let inner_thread_id = format!("{conversation_id};messageid={root_id}");
        self.schedule_with_target(
            inner_thread_id,
            Some(root_id),
            outgoing,
            send_at,
            composer,
            true,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule_with_target(
        &mut self,
        inner_thread_id: String,
        thread_root_id: Option<String>,
        outgoing: Outgoing,
        send_at: DateTime<Utc>,
        composer: Entity<Composer>,
        inline_reply: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let blocked = if inline_reply || !self.in_feed() {
            None
        } else if outgoing.banner.is_some() {
            Some("conversation.notice.schedule_announcement")
        } else {
            (self.has_subject(cx)).then_some("conversation.notice.schedule_post_subject")
        };
        if let Some(reason) = blocked {
            self.notice = Some(crate::i18n::tr(reason));
            composer.update(cx, |composer, cx| composer.fail_schedule(cx));
            cx.notify();
            return;
        }
        if outgoing.exceeds_message_size_limit() {
            self.notice = Some(crate::i18n::tr("conversation.notice.message_too_large"));
            composer.update(cx, |composer, cx| composer.fail_schedule(cx));
            cx.notify();
            return;
        }
        let html = scheduled_html(&outgoing);
        let images = outgoing.extras().images;
        let to_edit = outgoing.files_to_edit();
        let mentions = outgoing.mentions;
        let cards = outgoing.cards;
        let replies = outgoing.replies;
        let limit_replies = outgoing.limit_replies;
        let files: Vec<teams_core::FileReference> = (outgoing.files.into_iter())
            .map(|file| file.reference)
            .collect();
        if self.app.read(cx).mode.demo {
            let draft = demo_draft(
                &inner_thread_id,
                &html,
                &mentions,
                &replies,
                &files,
                send_at,
            );
            self.app
                .update(cx, |state, cx| state.scheduled_upserted(draft, cx));
            self.finish_scheduling(&conversation_id, None, &composer, inline_reply, window, cx);
            return;
        }
        let Some(engine) = self.scheduled_engine(cx) else {
            composer.update(cx, |composer, cx| composer.fail_schedule(cx));
            return;
        };
        let quoted_ids: Vec<String> = replies.into_iter().map(|reply| reply.message_id).collect();
        let target = conversation_id.clone();
        let receiver = runtime::spawn(async move {
            engine
                .schedule_message_with_extras(
                    &target,
                    thread_root_id.as_deref(),
                    &html,
                    &mentions,
                    teams_core::ScheduledExtras {
                        quoted_ids: &quoted_ids,
                        files: &files,
                        images: &images,
                        cards: &cards,
                        limit_replies,
                    },
                    send_at,
                )
                .await
        });
        let app = self.app.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            if let Ok(Ok((_, recovered))) = &result {
                let chat = recovered
                    .as_ref()
                    .map_or(&conversation_id, |chat| &chat.conversation_id)
                    .clone();
                app.update(cx, |state, cx| state.give_edit_access(chat, to_edit, cx));
            }
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok((draft, recovered))) => {
                    this.app
                        .update(cx, |state, cx| state.scheduled_upserted(draft, cx));
                    this.finish_scheduling(
                        &conversation_id,
                        recovered.as_ref(),
                        &composer,
                        inline_reply,
                        window,
                        cx,
                    );
                }
                Ok(Err(error)) => this.fail_scheduling(&composer, &short_error(&error), cx),
                Err(error) => this.fail_scheduling(&composer, &short_error(&error), cx),
            })
            .ok();
        })
        .detach();
    }

    fn finish_scheduling(
        &mut self,
        conversation_id: &str,
        recovered: Option<&teams_core::RecoveredChat>,
        composer: &Entity<Composer>,
        inline_reply: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        composer.update(cx, |composer, cx| {
            composer.finish_schedule(conversation_id, recovered, window, cx)
        });
        if inline_reply {
            self.end_reply_editor(composer, cx);
        } else if self.in_feed() && !self.composer.read(cx).has_live_content(cx) {
            // A reply scheduled from a thread leaves the unfinished post on screen alone.
            self.close_new_post(cx);
        }
        self.rebuild(false, cx);
        if !inline_reply && !self.feed_newest_first(cx) {
            self.scroller
                .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        }
    }

    fn fail_scheduling(
        &mut self,
        composer: &Entity<Composer>,
        error: &str,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(crate::i18n::tr_with(
            "conversation.notice.schedule_failed",
            &[("error", error)],
        ));
        composer.update(cx, |composer, cx| composer.fail_schedule(cx));
        cx.notify();
    }

    pub(super) fn begin_scheduled_edit(
        &mut self,
        draft_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self
            .scheduled_draft(draft_id, cx)
            .filter(|draft| !draft.id.is_empty())
        else {
            return;
        };
        let failed = self.conversation_id().and_then(|conversation_id| {
            self.app.update(cx, |state, _| {
                state.take_up_failed_edit(&conversation_id, None, Some(draft_id))
            })
        });
        let (number, mut outgoing) = match failed {
            Some((number, outgoing)) => (Some(number), outgoing),
            None => (None, scheduled_outgoing(&draft)),
        };
        let excerpt = outgoing
            .text()
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| truncated(line, EXCERPT_CHARS))
            .unwrap_or_default();
        outgoing.edit = Some(EditPreview {
            message_id: draft.id,
            excerpt,
            scheduled: Some(draft.send_at),
            post: false,
            kept: Default::default(),
        });
        self.put_edit_in_box(outgoing, number, window, cx);
    }

    pub(super) fn send_scheduled_edit(
        &mut self,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = outgoing.edit.as_ref() else {
            return;
        };
        let changeable = self
            .scheduled_draft(&edit.message_id, cx)
            .is_some_and(|draft| {
                !draft.id.is_empty() && !self.scheduled_in_flight.contains(&draft.id)
            });
        if !changeable {
            self.notice = Some(crate::i18n::tr("conversation.notice.scheduled_edit_lost"));
            self.take_back_edit(outgoing, window, cx);
            return;
        }
        if outgoing.exceeds_message_size_limit() {
            self.notice = Some(crate::i18n::tr("conversation.notice.message_too_large"));
            self.take_back_edit(outgoing, window, cx);
            return;
        }
        // `scheduled_engine` says why.
        if !self.app.read(cx).mode.demo && self.scheduled_engine(cx).is_none() {
            self.take_back_edit(outgoing, window, cx);
            return;
        }
        self.change_scheduled(
            &edit.message_id.clone(),
            ScheduledAction::Update(Box::new(outgoing)),
            window,
            cx,
        );
    }

    pub(super) fn send_scheduled_now(
        &mut self,
        draft_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_scheduled(draft_id, ScheduledAction::SendNow, window, cx);
    }

    pub(super) fn delete_scheduled(
        &mut self,
        draft_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_scheduled(draft_id, ScheduledAction::Delete, window, cx);
    }

    pub(super) fn retry_scheduled(
        &mut self,
        draft_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The box holds a newer text than the one that failed.
        if self.composer.read(cx).is_editing_scheduled(draft_id) {
            self.composer
                .update(cx, |composer, cx| composer.focus(window, cx));
            return;
        }
        let failure = (self.scheduled_failure).take_if(|failure| failure.draft_id == draft_id);
        let text = || {
            let text = self.app.read(cx).failed_edits.scheduled(draft_id)?;
            Some(ScheduledAction::Update(Box::new(text.clone())))
        };
        if let Some(action) = failure.map(|failure| failure.action).or_else(text) {
            self.change_scheduled(draft_id, action, window, cx);
        }
    }

    fn change_scheduled(
        &mut self,
        draft_id: &str,
        action: ScheduledAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self
            .scheduled_draft(draft_id, cx)
            .filter(|draft| !draft.id.is_empty())
        else {
            return;
        };
        if !self.scheduled_in_flight.insert(draft.id.clone()) {
            return;
        }
        self.scheduled_failure = None;
        let number = match &action {
            ScheduledAction::Update(outgoing) => self.keep_edit(outgoing, true, cx),
            _ => None,
        };
        let app = self.app.clone();
        let settle = move |failed: bool, cx: &mut App| {
            if let Some(number) = number {
                app.update(cx, |state, _| state.failed_edits.settle(number, failed));
            }
        };
        if self.app.read(cx).mode.demo {
            settle(false, cx);
            self.scheduled_in_flight.remove(&draft.id);
            self.apply_scheduled_change(&draft, &action, cx);
            return;
        }
        let Some(engine) = self.scheduled_engine(cx) else {
            settle(true, cx);
            self.scheduled_in_flight.remove(&draft.id);
            return;
        };
        let (call_draft, call_action) = (draft.clone(), action.clone());
        let receiver = runtime::spawn(async move {
            match call_action {
                ScheduledAction::Update(outgoing) => {
                    let html = scheduled_html(&outgoing);
                    let quoted_ids: Vec<String> = (outgoing.replies.iter())
                        .map(|reply| reply.message_id.clone())
                        .collect();
                    engine
                        .update_scheduled_with_quotes(
                            &call_draft,
                            &html,
                            &outgoing.mentions,
                            &quoted_ids,
                        )
                        .await
                        .map(Changed::Updated)
                }
                ScheduledAction::SendNow => engine
                    .send_scheduled_as_stored(&call_draft)
                    .await
                    .map(|()| Changed::Deleted),
                ScheduledAction::Delete => engine
                    .cancel_scheduled(&call_draft.id)
                    .await
                    .map(|_| Changed::Deleted),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            // Also when the window is closed by now.
            AsyncApp::update(cx, |cx| settle(!matches!(result, Ok(Ok(_))), cx));
            this.update_in(cx, |this, _, cx| {
                this.scheduled_in_flight.remove(&draft.id);
                match result {
                    Ok(Ok(Changed::Updated(updated))) => {
                        this.app
                            .update(cx, |state, cx| state.scheduled_upserted(updated, cx));
                        this.rebuild(false, cx);
                    }
                    Ok(Ok(Changed::Deleted)) => this.apply_scheduled_change(&draft, &action, cx),
                    _ => {
                        this.fail_scheduled_change(draft.id.clone(), action, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Said unless another chat was opened since then.
    pub(super) fn fail_scheduled_change(
        &mut self,
        draft_id: String,
        action: ScheduledAction,
        cx: &mut Context<Self>,
    ) {
        // A text is kept with the other edits.
        if !matches!(action, ScheduledAction::Update(_)) {
            let draft_id = draft_id.clone();
            self.scheduled_failure = Some(ScheduledFailure { draft_id, action });
        }
        self.rebuild(false, cx);
        let failed = Delivery::Scheduled(ScheduledState::ChangeFailed);
        let (rows, key) = (self.scheduled_rows(None, cx), scheduled_key(&draft_id));
        if (rows.iter()).any(|row| row.key == key && row.delivery == failed) {
            self.say(crate::i18n::tr("message_row.scheduled_change_failed"), cx);
        }
    }

    fn apply_scheduled_change(
        &mut self,
        draft: &ScheduledDraft,
        action: &ScheduledAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            ScheduledAction::Update(outgoing) => {
                let html = scheduled_html(outgoing);
                let (mut html, mut properties) =
                    demo_content(&html, &outgoing.mentions, &outgoing.replies, &[]);
                teams_core::keep_scheduled_extras(draft, &mut html, &mut properties);
                let updated = ScheduledDraft {
                    html,
                    properties,
                    ..draft.clone()
                };
                self.app
                    .update(cx, |state, cx| state.scheduled_upserted(updated, cx));
            }
            ScheduledAction::SendNow | ScheduledAction::Delete => self
                .app
                .update(cx, |state, cx| state.scheduled_removed(&draft.id, cx)),
        }
        self.rebuild(false, cx);
    }

    pub(super) fn scheduled_row_actions(
        &self,
        row: &MessageRow,
        view: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<ScheduledRowActions> {
        let draft_id = draft_id_of(&row.key)?.to_owned();
        // These links run inside this window's update, which `handle.update` cannot reenter: defer it.
        let handle = window.window_handle();
        let link = |run: fn(&mut Self, &str, &mut Window, &mut Context<Self>)| -> RowAction {
            let (view, draft_id) = (view.clone(), draft_id.clone());
            Some(Box::new(move |cx: &mut App| {
                let (view, draft_id) = (view.clone(), draft_id.clone());
                cx.defer(move |cx| {
                    handle
                        .update(cx, move |_, window, cx| {
                            view.update(cx, |this, cx| run(this, &draft_id, window, cx))
                                .ok();
                        })
                        .ok();
                });
            }))
        };
        let action = |run: fn(&mut Self, &str, &mut Window, &mut Context<Self>)| -> Action {
            let (view, draft_id) = (view.clone(), draft_id.clone());
            Rc::new(move |window, cx| {
                view.update(cx, |this, cx| run(this, &draft_id, window, cx))
                    .ok();
            })
        };
        let hover = |slot: HoverSlot| -> HoverChange {
            let (view, key) = (view.clone(), row.key.clone());
            Rc::new(move |hovered: bool, cx: &mut App| {
                view.update(cx, |this, cx| this.set_hover(slot, &key, hovered, cx))
                    .ok();
            })
        };
        let visible = view
            .upgrade()
            .is_some_and(|entity| entity.read(cx).toolbar_visible(&row.key, cx));
        Some(ScheduledRowActions {
            delivery: DeliveryActions {
                retry: link(Self::retry_scheduled),
                delete: link(Self::delete_scheduled),
                send_now: link(Self::send_scheduled_now),
            },
            menu: visible.then(|| ScheduledMenu {
                key: row.key.clone(),
                edit: action(Self::begin_scheduled_edit),
                send_now: action(Self::send_scheduled_now),
                delete: action(Self::delete_scheduled),
                hover: hover(HoverSlot::Toolbar),
            }),
            hovered: hover(HoverSlot::Row),
        })
    }
}

use std::sync::Arc;

use chrono::Utc;
use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;

#[derive(Clone, Copy)]
enum ActivityChange {
    Read,
    Unread,
    Remove,
}

fn reload_unless(done: Task<bool>, cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| {
        if !done.await {
            this.update(cx, |_, cx| cx.emit(AppEvent::Activity)).ok();
        }
    })
    .detach();
}

impl AppState {
    pub fn mark_activity_read(&mut self, message_ids: Vec<String>, cx: &mut Context<Self>) {
        let done = self.change_activity(ActivityChange::Read, message_ids, cx);
        reload_unless(done, cx);
    }

    pub fn mark_activity_unread(&mut self, message_id: String, cx: &mut Context<Self>) {
        let done = self.change_activity(ActivityChange::Unread, vec![message_id], cx);
        reload_unless(done, cx);
    }

    /// Whether the entry is gone, also in the demo.
    pub fn remove_activity(&mut self, message_id: String, cx: &mut Context<Self>) -> Task<bool> {
        self.change_activity(ActivityChange::Remove, vec![message_id], cx)
    }

    fn change_activity(
        &self,
        change: ActivityChange,
        message_ids: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let receiver = if let Some(engine) = self.activity_engine() {
            crate::runtime::spawn(async move {
                let mut all_done = true;
                for message_id in &message_ids {
                    let sent = match change {
                        ActivityChange::Read => engine.mark_activity_read(message_id).await,
                        ActivityChange::Unread => engine.mark_activity_unread(message_id).await,
                        ActivityChange::Remove => engine.remove_activity(message_id).await,
                    };
                    all_done &= sent.is_ok();
                }
                all_done
            })
        } else if let Some(session) = self.personal_activity_session() {
            let store = self.store.clone();
            crate::runtime::spawn(async move {
                let feed = chatsvc::ActivityFeed::with_conversation_url(
                    chatsvc::personal::PersonalCookieTransport::new(
                        &session.with_independent_page_queue(),
                    ),
                    chatsvc::personal::activity_feed_url(),
                );
                let mut done = Vec::new();
                for message_id in &message_ids {
                    let sent = match change {
                        ActivityChange::Read => feed.mark_read(message_id).await,
                        ActivityChange::Unread => feed.mark_unread(message_id).await,
                        ActivityChange::Remove => feed.remove(message_id).await,
                    };
                    if sent.is_ok() {
                        done.push(message_id);
                    }
                }
                if !done.is_empty() {
                    crate::personal_sync::record_personal_activity(&session, &store, |marks| {
                        for message_id in &done {
                            match change {
                                ActivityChange::Read => marks.read(message_id),
                                ActivityChange::Unread => marks.unread(message_id),
                                ActivityChange::Remove => marks.removed(message_id),
                            }
                        }
                    });
                }
                done.len() == message_ids.len()
            })
        } else {
            return Task::ready(self.mode.demo);
        };
        cx.background_executor()
            .spawn(async move { matches!(receiver.await, Ok(true)) })
    }

    pub fn mark_all_activity_read(&mut self, cx: &mut Context<Self>) {
        if let Some(engine) = self.engine.clone() {
            if self.mode.read_only {
                return;
            }
            self.run_chat_action(
                app_base::ui_locale::tr("sidebar.mark_all_read"),
                async move { engine.mark_all_activity_read().await },
                |_, cx| cx.emit(AppEvent::Activity),
                |_, _| {},
                cx,
            );
            return;
        }
        let Some(session) = self.personal_activity_session() else {
            return;
        };
        let store = self.store.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("sidebar.mark_all_read"),
            async move {
                let transport = chatsvc::personal::PersonalCookieTransport::new(
                    &session.with_independent_page_queue(),
                );
                let feed = chatsvc::ActivityFeed::with_conversation_url(
                    transport,
                    chatsvc::personal::activity_feed_url(),
                );
                let now_ms = Utc::now().timestamp_millis();
                feed.mark_all_read(now_ms).await?;
                crate::personal_sync::record_personal_activity(&session, &store, |marks| {
                    marks.all_read(now_ms)
                });
                Ok(())
            },
            |_, cx| cx.emit(AppEvent::Activity),
            |_, _| {},
            cx,
        );
    }

    fn activity_engine(&self) -> Option<Arc<Engine>> {
        self.engine.clone().filter(|_| !self.mode.read_only)
    }

    fn personal_activity_session(&self) -> Option<session::Session> {
        self.personal_session
            .clone()
            .filter(|_| !self.mode.read_only)
    }
}

use std::sync::Arc;

use chrono::Utc;
use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;

const META_ACTIVITY_FEED: &str = "activity_feed";

impl AppState {
    pub fn mark_activity_read(&mut self, message_ids: Vec<String>, cx: &mut Context<Self>) {
        if let Some(engine) = self.activity_engine() {
            let receiver = crate::runtime::spawn(async move {
                let mut all_marked = true;
                for message_id in &message_ids {
                    all_marked &= engine.mark_activity_read(message_id).await.is_ok();
                }
                all_marked
            });
            cx.spawn(async move |this, cx| {
                if !matches!(receiver.await, Ok(true)) {
                    this.update(cx, |_, cx| cx.emit(AppEvent::Activity)).ok();
                }
            })
            .detach();
            return;
        }
        let Some(session) = self.personal_activity_session() else {
            return;
        };
        let store = self.store.clone();
        let receiver = crate::runtime::spawn(async move {
            let transport = chatsvc::personal::PersonalCookieTransport::new(
                &session.with_independent_page_queue(),
            );
            let feed = chatsvc::ActivityFeed::with_conversation_url(
                transport,
                chatsvc::personal::activity_feed_url(),
            );
            let mut marked = Vec::new();
            let mut all_marked = true;
            for message_id in &message_ids {
                if feed.mark_read(message_id).await.is_ok() {
                    marked.push(message_id.clone());
                } else {
                    all_marked = false;
                }
            }
            if !marked.is_empty() {
                update_stored_activity(&store, |snapshot| {
                    for message_id in &marked {
                        snapshot.mark_read(message_id);
                    }
                });
            }
            all_marked
        });
        cx.spawn(async move |this, cx| {
            if !matches!(receiver.await, Ok(true)) {
                this.update(cx, |_, cx| cx.emit(AppEvent::Activity)).ok();
            }
        })
        .detach();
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
                update_stored_activity(&store, |snapshot| {
                    snapshot.mark_all_read(now_ms);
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

fn update_stored_activity(
    store: &store::Store,
    apply: impl FnOnce(&mut chatsvc::ActivitySnapshot),
) {
    let Some(text) = store.meta(META_ACTIVITY_FEED).ok().flatten() else {
        return;
    };
    let Ok(mut snapshot) = serde_json::from_str::<chatsvc::ActivitySnapshot>(&text) else {
        return;
    };
    apply(&mut snapshot);
    if let Ok(serialized) = serde_json::to_string(&snapshot) {
        let _ = store.set_meta(META_ACTIVITY_FEED, &serialized);
    }
}

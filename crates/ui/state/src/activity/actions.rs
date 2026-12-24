use std::sync::Arc;

use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;

impl AppState {
    pub fn mark_activity_read(&mut self, message_ids: Vec<String>, cx: &mut Context<Self>) {
        let Some(engine) = self.activity_engine() else {
            return;
        };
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
    }

    pub fn mark_all_activity_read(&mut self, cx: &mut Context<Self>) {
        let Some(Some(engine)) = self.chat_action_engine(cx) else {
            return;
        };
        self.run_chat_action(
            app_base::ui_locale::tr("sidebar.mark_all_read"),
            async move { engine.mark_all_activity_read().await },
            |_, cx| cx.emit(AppEvent::Activity),
            |_, _| {},
            cx,
        );
    }

    fn activity_engine(&self) -> Option<Arc<Engine>> {
        self.engine.clone().filter(|_| !self.mode.read_only)
    }
}

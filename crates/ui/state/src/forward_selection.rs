use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::rows::{Delivery, MessageRow};

pub const FORWARD_SELECTION_LIMIT: usize = 5;
pub const FORWARD_IMAGE_LIMIT: usize = 5;
pub fn forward_label() -> String {
    app_base::ui_locale::tr("state.forward.forward")
}
pub fn this_message_label() -> String {
    app_base::ui_locale::tr("state.forward.this_message")
}
pub fn multiple_messages_label() -> String {
    app_base::ui_locale::tr("state.forward.multiple_messages")
}
pub fn next_label() -> String {
    app_base::ui_locale::tr("state.forward.next")
}
pub fn cancel_label() -> String {
    app_base::ui_locale::tr("common.cancel")
}
pub fn limit_reason() -> String {
    app_base::ui_locale::tr("state.forward.limit_reason")
}
pub fn image_limit_reason() -> String {
    app_base::ui_locale::tr("state.forward.image_limit_reason")
}
pub fn undelivered_reason() -> String {
    app_base::ui_locale::tr("state.forward.undelivered_reason")
}
pub fn scheduled_reason() -> String {
    app_base::ui_locale::tr("state.forward.scheduled_reason")
}
pub fn default_reason() -> String {
    app_base::ui_locale::tr("state.forward.default_reason")
}

pub fn selected_count_label(count: usize) -> String {
    app_base::ui_locale::tr_with("state.forward.selected", &[("count", &count.to_string())])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardSelection {
    conversation_id: String,
    message_ids: Vec<String>,
}

impl ForwardSelection {
    pub fn starting_with(conversation_id: &str, message_id: &str) -> Self {
        ForwardSelection {
            conversation_id: conversation_id.to_owned(),
            message_ids: vec![message_id.to_owned()],
        }
    }

    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn message_ids(&self) -> &[String] {
        &self.message_ids
    }

    pub fn contains(&self, message_id: &str) -> bool {
        self.message_ids
            .iter()
            .any(|selected| selected == message_id)
    }

    pub fn len(&self) -> usize {
        self.message_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.message_ids.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.message_ids.len() >= FORWARD_SELECTION_LIMIT
    }

    /// Removes a selected message or adds a new one; returns false when the limit refuses it.
    pub fn toggle(&mut self, message_id: &str) -> bool {
        if let Some(position) = self
            .message_ids
            .iter()
            .position(|selected| selected == message_id)
        {
            self.message_ids.remove(position);
            return true;
        }
        if self.is_full() {
            return false;
        }
        self.message_ids.push(message_id.to_owned());
        true
    }

    /// `rows` in timeline order; the result keeps only the selected rows, oldest first.
    pub fn ordered_ids<'a>(&self, rows: impl IntoIterator<Item = &'a MessageRow>) -> Vec<String> {
        rows.into_iter()
            .filter(|row| self.contains(&row.key))
            .map(|row| row.key.clone())
            .collect()
    }
}

/// Why `row` cannot be checked now, in Teams' words; `None` when it can.
pub fn block_reason(
    row: &MessageRow,
    selection: &ForwardSelection,
    selected_image_count: usize,
) -> Option<String> {
    if selection.contains(&row.key) {
        return None;
    }
    match row.delivery {
        Delivery::Sending | Delivery::Failed(_) => return Some(undelivered_reason()),
        Delivery::Scheduled(_) => return Some(scheduled_reason()),
        Delivery::Delivered => {}
    }
    if row.deleted || row.call.is_some() || row.hides_content() {
        return Some(default_reason());
    }
    if !row.images.is_empty() && selected_image_count + row.images.len() > FORWARD_IMAGE_LIMIT {
        return Some(image_limit_reason());
    }
    if selection.is_full() {
        return Some(limit_reason());
    }
    None
}

impl AppState {
    pub fn start_forward_selection(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.forward"), None, cx);
            return;
        }
        if self
            .message_record(conversation_id, message_id)
            .is_some_and(|record| teams_core::images(&record).len() > FORWARD_IMAGE_LIMIT)
        {
            self.raise_notice(image_limit_reason(), None, cx);
            return;
        }
        self.forward_selection = Some(ForwardSelection::starting_with(conversation_id, message_id));
        cx.emit(AppEvent::ForwardSelection);
        cx.notify();
    }

    pub fn toggle_forward_selected(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let Some(selection) = self.forward_selection.as_mut() else {
            return;
        };
        if selection.toggle(message_id) {
            cx.emit(AppEvent::ForwardSelection);
            cx.notify();
        }
    }

    pub fn cancel_forward_selection(&mut self, cx: &mut Context<Self>) {
        if self.forward_selection.take().is_some() {
            cx.emit(AppEvent::ForwardSelection);
            cx.notify();
        }
    }

    /// `ordered_ids` are the selected messages, oldest first. The selection stays until the forward is sent.
    pub fn forward_selected(&mut self, ordered_ids: &[String], cx: &mut Context<Self>) {
        let Some(conversation_id) = self
            .forward_selection
            .as_ref()
            .map(|selection| selection.conversation_id().to_owned())
        else {
            return;
        };
        if !ordered_ids.is_empty() {
            self.request_forward_messages(&conversation_id, ordered_ids, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Delivery, FORWARD_SELECTION_LIMIT, ForwardSelection, MessageRow, block_reason,
        default_reason, image_limit_reason, limit_reason, scheduled_reason, selected_count_label,
        undelivered_reason,
    };
    use crate::rows::ScheduledState;
    use teams_core::ImageRef;

    fn row(key: &str) -> MessageRow {
        crate::pending_rows::pending_row(
            key.to_owned(),
            "chat".to_owned(),
            None,
            chrono::Utc::now(),
            &crate::scheduled_rows::scheduled_outgoing(&teams_core::ScheduledDraft {
                id: key.to_owned(),
                client_message_id: key.to_owned(),
                inner_thread_id: "chat".to_owned(),
                send_at: chrono::Utc::now(),
                html: "<p>hello</p>".to_owned(),
                properties: serde_json::json!({}),
                delivery_state: None,
            }),
            Delivery::Delivered,
        )
    }

    fn image() -> ImageRef {
        ImageRef {
            id: "image".into(),
            url: "https://example.invalid/image.png".into(),
            width: None,
            height: None,
            alt: None,
        }
    }

    #[test]
    fn the_first_message_is_selected_and_toggling_adds_or_removes() {
        let mut selection = ForwardSelection::starting_with("chat", "m1");
        assert_eq!(selection.message_ids(), ["m1"]);
        assert!(selection.toggle("m2"));
        assert!(selection.contains("m2"));
        assert!(selection.toggle("m1"));
        assert_eq!(selection.message_ids(), ["m2"]);
        assert!(selection.toggle("m2"));
        assert!(selection.is_empty());
    }

    #[gpui_kit::test]
    fn a_message_with_six_pictures_is_not_offered_to_forward(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.update(|cx| {
            cx.new(|_| crate::app_state::AppState::new(store.clone(), Default::default()))
        });
        for (id, pictures) in [("five", 5), ("six", 6)] {
            let message = store::MessageRecord {
                conversation_id: "chat".into(),
                message_id: id.into(),
                body_html: (0..pictures)
                    .map(|n| format!("<img src=\"https://example.invalid/{n}.png\">"))
                    .collect(),
                ..Default::default()
            };
            store.upsert_messages(&[message]).unwrap();
        }
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.request_forward("chat", "five", cx);
                assert!(state.take_forward_request().is_some() && state.notice.is_none());
                state.request_forward("chat", "six", cx);
                assert!(state.take_forward_request().is_none());
                assert_eq!(state.notice.take().unwrap().text, image_limit_reason());
                state.start_forward_selection("chat", "six", cx);
                assert!(state.forward_selection.is_none() && state.notice.is_some());
            })
        });
    }

    #[test]
    fn a_sixth_message_is_refused() {
        let mut selection = ForwardSelection::starting_with("chat", "m1");
        for id in ["m2", "m3", "m4", "m5"] {
            assert!(selection.toggle(id));
        }
        assert!(selection.is_full());
        assert!(!selection.toggle("m6"));
        assert_eq!(selection.len(), FORWARD_SELECTION_LIMIT);
        assert_eq!(
            block_reason(&row("m6"), &selection, 0),
            Some(limit_reason())
        );
        assert_eq!(block_reason(&row("m3"), &selection, 0), None);
    }

    #[test]
    fn the_order_follows_the_timeline_not_the_clicks() {
        let mut selection = ForwardSelection::starting_with("chat", "m3");
        selection.toggle("m1");
        let rows = [row("m1"), row("m2"), row("m3")];
        assert_eq!(selection.ordered_ids(rows.iter()), ["m1", "m3"]);
    }

    #[test]
    fn unsent_scheduled_deleted_and_call_rows_cannot_be_checked() {
        let selection = ForwardSelection::starting_with("chat", "m1");
        let mut sending = row("a");
        sending.delivery = Delivery::Sending;
        assert_eq!(
            block_reason(&sending, &selection, 0),
            Some(undelivered_reason())
        );
        let mut failed = row("b");
        failed.delivery = Delivery::Failed("offline".into());
        assert_eq!(
            block_reason(&failed, &selection, 0),
            Some(undelivered_reason())
        );
        let mut scheduled = row("c");
        scheduled.delivery = Delivery::Scheduled(ScheduledState::Waiting);
        assert_eq!(
            block_reason(&scheduled, &selection, 0),
            Some(scheduled_reason())
        );
        let mut deleted = row("d");
        deleted.deleted = true;
        assert_eq!(
            block_reason(&deleted, &selection, 0),
            Some(default_reason())
        );
        let mut blocked = row("e");
        blocked.policy_mark = Some(teams_core::PolicyMark {
            rule: teams_core::PolicyRule::Organization,
            blocked: true,
            reported: false,
            has_case: false,
        });
        blocked.own = true;
        assert_eq!(block_reason(&blocked, &selection, 0), None);
        blocked.own = false;
        assert_eq!(
            block_reason(&blocked, &selection, 0),
            Some(default_reason())
        );
    }

    #[test]
    fn images_over_the_combined_limit_block_the_row() {
        let selection = ForwardSelection::starting_with("chat", "m1");
        let mut pictures = row("p");
        pictures.images = vec![image(), image()];
        assert_eq!(block_reason(&pictures, &selection, 3), None);
        assert_eq!(
            block_reason(&pictures, &selection, 4),
            Some(image_limit_reason())
        );
    }

    #[test]
    fn the_footer_counts_the_selection() {
        assert_eq!(selected_count_label(3), "3 selected");
    }
}

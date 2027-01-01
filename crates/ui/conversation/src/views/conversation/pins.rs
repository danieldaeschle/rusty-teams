use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;
use store::MessageRecord;

use super::ConversationView;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;

use crate::app_state::{AppState, Selection, selection_title};
use crate::channel_menu::post_pin_dialog;
use crate::i18n::tr;
use crate::post_follow::post_followed;
use crate::rows::{Row, reply_excerpt};
use crate::runtime;
use crate::views::message_actions::Action;
use crate::views::pin_banner::{PinBannerActions, PinBannerData, cycle_pin, render_pin_banner};
use crate::views::report_dialog::open_report_dialog;

pub(super) struct PinPreview {
    author: Option<String>,
    text: String,
}

impl PinPreview {
    fn of(record: &MessageRecord) -> Self {
        PinPreview {
            author: record.sender_name.clone(),
            text: reply_excerpt(record),
        }
    }
}

fn confirm_post_pin(
    state: &Entity<AppState>,
    channel_id: &str,
    message_id: &str,
    pin: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let dialog = post_pin_dialog(pin);
    let (state, channel_id, message_id) =
        (state.clone(), channel_id.to_owned(), message_id.to_owned());
    let (title, body, confirm_label) = (dialog.title, dialog.body, dialog.confirm);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let confirm_label = confirm_label.clone();
        let (state, channel_id, message_id) =
            (state.clone(), channel_id.clone(), message_id.clone());
        let cancel = Button::new("post-pin-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new("post-pin-confirm")
            .label(confirm_label)
            .primary()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| {
                    state.set_pinned(&channel_id, &message_id, pin, cx)
                });
                window.close_dialog(cx);
            });
        alert
            .title(title.clone())
            .description(body.clone())
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
    });
}

impl ConversationView {
    pub(super) fn chat_id(&self) -> Option<String> {
        match self.current.as_ref()?.selection {
            Selection::Chat(ref chat_id) => Some(chat_id.clone()),
            Selection::Channel(_) => None,
        }
    }

    pub(super) fn pin_conversation_id(&self) -> Option<String> {
        self.current
            .as_ref()
            .map(|current| current.selection.conversation_id().to_owned())
    }

    pub(super) fn refresh_pin_previews(&mut self, cx: &mut Context<Self>) {
        self.pin_previews.clear();
        self.pin_fetches.clear();
        self.pin_index = 0;
        let Some(conversation_id) = self.pin_conversation_id() else {
            return;
        };
        self.update_pin_previews(&conversation_id, cx);
        cx.notify();
    }

    pub(super) fn on_pins_changed(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if self.pin_conversation_id().as_deref() != Some(conversation_id) {
            return;
        }
        self.pin_index = 0;
        self.reload_channel_tabs(cx);
        self.update_pin_previews(conversation_id, cx);
        cx.notify();
    }

    pub(super) fn update_pin_previews(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let ids: Vec<String> = state
            .pinned_messages(conversation_id)
            .iter()
            .map(|pin| pin.message_id.clone())
            .collect();
        let records = state
            .store
            .messages_by_id(conversation_id, &ids)
            .unwrap_or_default();
        let mut previews: HashMap<String, PinPreview> = records
            .into_iter()
            .map(|(message_id, record)| (message_id, PinPreview::of(&record)))
            .collect();
        for id in &ids {
            if !previews.contains_key(id)
                && let Some(preview) = self.pin_previews.remove(id)
            {
                previews.insert(id.clone(), preview);
            }
        }
        self.pin_previews = previews;
        let count = ids.len();
        if self.pin_index >= count {
            self.pin_index = 0;
        }
        for id in ids {
            if !self.pin_previews.contains_key(&id) {
                self.fetch_pin_preview(conversation_id, id, cx);
            }
        }
    }

    fn fetch_pin_preview(
        &mut self,
        conversation_id: &str,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.app.read(cx).engine.clone() else {
            return;
        };
        if self.chat_id().is_none() || !self.pin_fetches.insert(message_id.clone()) {
            return;
        }
        let conversation_id = conversation_id.to_owned();
        let task_conversation_id = conversation_id.clone();
        let task_message_id = message_id.clone();
        let receiver = runtime::spawn(async move {
            engine
                .fetch_chat_message(&task_conversation_id, &task_message_id)
                .await
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(record))) = receiver.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.conversation_id().as_deref() == Some(conversation_id.as_str()) {
                    this.pin_previews
                        .insert(message_id, PinPreview::of(&record));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn pin_action(
        &self,
        view: WeakEntity<Self>,
        run: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> Action {
        Rc::new(move |window, cx| {
            view.update(cx, |this, cx| run(this, window, cx)).ok();
        })
    }

    pub(super) fn render_pin_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let conversation_id = self.chat_id()?;
        let pins = self.app.read(cx).pinned_messages(&conversation_id);
        let pin = pins.get(self.pin_index)?;
        let preview = self.pin_previews.get(&pin.message_id);
        let data = PinBannerData {
            author: preview.and_then(|preview| preview.author.clone()),
            preview: preview.map(|preview| preview.text.clone()),
            position: self.pin_index,
            total: pins.len(),
        };
        let view = cx.weak_entity();
        let actions = PinBannerActions {
            open: self.pin_action(view.clone(), |this, _, cx| this.open_shown_pin(cx)),
            previous: self.pin_action(view.clone(), |this, _, cx| this.step_pin(-1, cx)),
            next: self.pin_action(view.clone(), |this, _, cx| this.step_pin(1, cx)),
            unpin: self.pin_action(view, |this, _, cx| this.unpin_shown_pin(cx)),
        };
        Some(render_pin_banner(data, actions))
    }

    fn shown_pin_id(&self, cx: &App) -> Option<String> {
        let conversation_id = self.pin_conversation_id()?;
        self.app
            .read(cx)
            .pinned_messages(&conversation_id)
            .get(self.pin_index)
            .map(|pin| pin.message_id.clone())
    }

    fn open_shown_pin(&mut self, cx: &mut Context<Self>) {
        let (Some(conversation_id), Some(message_id)) =
            (self.pin_conversation_id(), self.shown_pin_id(cx))
        else {
            return;
        };
        self.jump_to_message(&conversation_id, &message_id, cx);
    }

    fn step_pin(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.pin_conversation_id() else {
            return;
        };
        let total = self.app.read(cx).pinned_messages(&conversation_id).len();
        self.pin_index = cycle_pin(self.pin_index, total, delta);
        cx.notify();
    }

    fn unpin_shown_pin(&mut self, cx: &mut Context<Self>) {
        let (Some(conversation_id), Some(message_id)) =
            (self.pin_conversation_id(), self.shown_pin_id(cx))
        else {
            return;
        };
        self.app.update(cx, |state, cx| {
            state.set_pinned(&conversation_id, &message_id, false, cx)
        });
    }

    pub(super) fn forward_message(&mut self, message_id: &str, cx: &mut Context<Self>) {
        if let Some(conversation_id) = self.conversation_id() {
            self.app.update(cx, |state, cx| {
                state.request_forward(&conversation_id, message_id, cx)
            });
        }
    }

    pub(super) fn copy_link(&mut self, message_id: &str, cx: &mut Context<Self>) {
        if let Some(conversation_id) = self.conversation_id() {
            self.app.update(cx, |state, cx| {
                state.copy_message_link(&conversation_id, message_id, cx)
            });
        }
    }

    pub(super) fn report_message(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let in_chat = self.chat_id().is_some();
        let reasons = self.rows.borrow().iter().find_map(|row| {
            let message = row.messages().find(|message| message.key == message_id)?;
            Some(self.app.read(cx).report_reasons(message, in_chat))
        });
        let Some(reasons) = reasons.filter(|reasons| !reasons.is_empty()) else {
            return;
        };
        open_report_dialog(
            self.app.clone(),
            conversation_id,
            message_id.to_owned(),
            reasons,
            window,
            cx,
        );
    }

    pub(super) fn share_to_outlook(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let conversation_id = current.selection.conversation_id().to_owned();
        let title = selection_title(&self.app.read(cx).sidebar, &current.selection);
        self.app.update(cx, |state, cx| {
            state.share_to_outlook(&conversation_id, message_id, &title, cx)
        });
    }

    pub(super) fn toggle_saved(&mut self, message_id: &str, cx: &mut Context<Self>) {
        if let Some(conversation_id) = self.conversation_id() {
            self.app.update(cx, |state, cx| {
                state.toggle_saved(&conversation_id, message_id, cx)
            });
        }
    }

    pub(super) fn set_reminder(
        &mut self,
        message_id: &str,
        remind_at: chrono::DateTime<chrono::Utc>,
        cx: &mut Context<Self>,
    ) {
        if let Some(conversation_id) = self.conversation_id() {
            self.app.update(cx, |state, cx| {
                state.set_reminder(&conversation_id, message_id, remind_at, cx)
            });
        }
    }

    pub(super) fn remove_reminder(&mut self, message_id: &str, cx: &mut Context<Self>) {
        if let Some(conversation_id) = self.conversation_id() {
            self.app.update(cx, |state, cx| {
                state.remove_reminder(&conversation_id, message_id, cx)
            });
        }
    }

    pub(super) fn toggle_pinned(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.pin_conversation_id() else {
            return;
        };
        if self.chat_id().is_some() {
            self.app.update(cx, |state, cx| {
                state.toggle_pinned(&conversation_id, message_id, cx)
            });
            return;
        }
        let pin = !self.app.read(cx).is_pinned(&conversation_id, message_id);
        confirm_post_pin(&self.app, &conversation_id, message_id, pin, window, cx);
    }

    /// `Some(followed)` for a channel root post, `None` for everything else.
    pub(super) fn post_follow(&self, message_id: &str, cx: &App) -> Option<bool> {
        if self.in_pane {
            // In the thread pane only the root of the thread can be followed.
            return (self.pinned_thread.as_deref() == Some(message_id))
                .then(|| self.pane_follow(cx))
                .flatten();
        }
        let Selection::Channel(ref channel_id) = self.current.as_ref()?.selection else {
            return None;
        };
        let in_rows = self.rows.borrow().iter().find_map(|row| match row {
            // A reply that is also a post of the channel has no follow state of its own.
            Row::Post(post) if post.root.key == message_id && post.root.reply_root.is_none() => {
                Some(
                    post.messages().any(|message| message.own)
                        || post.summary.as_ref().is_some_and(|summary| {
                            summary.repliers.iter().any(|replier| {
                                replier.sender_id.is_some()
                                    && replier.sender_id == self.my_user_id(cx)
                            })
                        }),
                )
            }
            _ => None,
        })?;
        let participated = in_rows || self.took_part_in(channel_id, message_id, cx);
        let state = self.app.read(cx).post_follow_state(channel_id, message_id);
        Some(post_followed(state, participated))
    }

    /// Whether we wrote the root or a stored reply of the thread, loaded in this view or not.
    /// The guess for a thread Teams has no follow state for, the same in the channel and the pane.
    fn took_part_in(&self, channel_id: &str, root_id: &str, cx: &App) -> bool {
        self.my_user_id(cx).is_some_and(|me| {
            self.app
                .read(cx)
                .store
                .thread_has_sender(channel_id, root_id, &me)
                .unwrap_or(false)
        })
    }

    /// `Some(followed)` for the thread the pane shows in a channel, `None` in a chat.
    pub(super) fn pane_follow(&self, cx: &App) -> Option<bool> {
        let Selection::Channel(ref channel_id) = self.current.as_ref()?.selection else {
            return None;
        };
        let root_id = self.pinned_thread.as_deref().filter(|_| self.in_pane)?;
        // Only used while Teams says nothing about the thread: writing the root or a reply
        // follows it.
        let in_rows = self
            .rows
            .borrow()
            .iter()
            .any(|row| matches!(row, Row::Message(message) if message.own));
        let participated = in_rows || self.took_part_in(channel_id, root_id, cx);
        let state = self.app.read(cx).post_follow_state(channel_id, root_id);
        Some(post_followed(state, participated))
    }

    pub(super) fn toggle_pane_follow(&mut self, cx: &mut Context<Self>) {
        if let Some(root_id) = self.pinned_thread.clone() {
            self.toggle_post_follow(&root_id, cx);
        }
    }

    pub(super) fn toggle_post_follow(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let Some(followed) = self.post_follow(message_id, cx) else {
            return;
        };
        let Some(channel_id) = self.pin_conversation_id() else {
            return;
        };
        self.app.update(cx, |state, cx| {
            state.set_post_followed(&channel_id, message_id, !followed, cx)
        });
    }

    pub(super) fn mark_unread_from(&mut self, message_id: &str, cx: &mut Context<Self>) {
        if let Some(chat_id) = self.chat_id() {
            self.app.update(cx, |state, cx| {
                state.mark_unread_from_message(&chat_id, message_id, cx)
            });
        }
    }
}

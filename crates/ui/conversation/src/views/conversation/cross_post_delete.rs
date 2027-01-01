//! Deleting a post that is in several channels.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::*;
use teams_core::CrossPostMark;

use super::ConversationView;
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::runtime;
use crate::views::cross_post::counted;

pub const CROSS_POST_DELETE_ALL_TAG: &str = "post/cross-post-delete-all";
pub const CROSS_POST_DELETE_TAG: &str = "post/cross-post-delete";
const DIALOG_WIDTH: f32 = 420.;

struct DeleteChoice {
    everywhere: bool,
    label: String,
}

impl Render for DeleteChoice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| CROSS_POST_DELETE_ALL_TAG.into())
            .child(
                Checkbox::new("cross-post-delete-all")
                    .label(self.label.clone())
                    .checked(self.everywhere)
                    .on_click(cx.listener(|choice, checked: &bool, window, cx| {
                        choice.everywhere = *checked;
                        window.refresh();
                        cx.notify();
                    })),
            )
    }
}

impl ConversationView {
    /// A post in several channels asks first whether it goes from all of them.
    pub(super) fn ask_to_delete(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mark = (self.own_record(key, cx))
            .and_then(|record| CrossPostMark::from_attachments(&teams_core::attachments(&record)));
        if mark.is_none() {
            return self.delete(key, None, cx);
        }
        let channel_id = self.conversation_id().unwrap_or_default();
        let choice = cx.new(|_| DeleteChoice {
            everywhere: false,
            label: tr("cross_post.delete_everywhere"),
        });
        let state = self.app.read(cx);
        if state.mode.demo {
            let count = crate::demo::CROSS_POST_CHANNELS.len();
            choice.update(cx, |choice, _| {
                choice.label = counted("cross_post.delete_all", count)
            });
        } else if let Some(engine) = state.engine.clone() {
            let message_id = key.to_owned();
            let read = runtime::spawn(async move {
                engine.cross_post_channels(&channel_id, &message_id).await
            });
            let choice = choice.downgrade();
            cx.spawn(async move |_, cx| {
                if let Ok(Ok(channels)) = read.await {
                    let label = counted("cross_post.delete_all", channels.len());
                    choice
                        .update(cx, |choice, cx| {
                            choice.label = label;
                            cx.notify();
                        })
                        .ok();
                }
            })
            .detach();
        }
        let (view, key) = (cx.weak_entity(), key.to_owned());
        window.open_dialog(cx, move |dialog: Dialog, _, _| {
            let (view, key, chosen) = (view.clone(), key.clone(), choice.clone());
            let cancel = Button::new("cross-post-delete-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let delete = Button::new("cross-post-delete")
                .debug_selector(|| CROSS_POST_DELETE_TAG.into())
                .primary()
                .label(tr("common.delete"))
                .on_click(move |_, window, cx| {
                    let everywhere = chosen.read(cx).everywhere;
                    view.update(cx, |view, cx| match everywhere {
                        true => view.delete_everywhere(&key, cx),
                        false => view.delete(&key, None, cx),
                    })
                    .ok();
                    window.close_dialog(cx);
                });
            dialog
                .title(tr("cross_post.delete_title"))
                .w(px(DIALOG_WIDTH))
                .child(choice.clone())
                .on_ok(|_, _, _| false)
                .footer(DialogFooter::new().child(cancel).child(delete))
        });
    }

    fn delete_everywhere(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let engine = (self.app).update(cx, |state, cx| state.chat_action_engine(cx));
        let Some(Some(engine)) = engine else {
            if self.app.read(cx).mode.demo {
                self.delete(message_id, None, cx);
            }
            return;
        };
        let channel_id = self.conversation_id().unwrap_or_default();
        let message_id = message_id.to_owned();
        let write =
            runtime::spawn(async move { engine.delete_cross_post(&channel_id, &message_id).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = write.await {
                this.update(cx, |this, cx| {
                    let error = short_error(&error);
                    let values = [("error", error.as_str())];
                    this.show_notice(&tr_with("conversation.notice.delete_failed", &values), cx);
                })
                .ok();
            }
        })
        .detach();
    }
}

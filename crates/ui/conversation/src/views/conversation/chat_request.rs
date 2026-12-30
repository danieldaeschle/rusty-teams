//! A chat somebody new started: Teams asks to accept or block it before the account can write.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::ConversationView;
use crate::app_state::Selection;
use crate::data::{Directory, first_other_user_id, is_one_on_one};
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::avatar::person_avatar;

const AVATAR_SIZE: f32 = 96.;
const TEXT_WIDTH: f32 = 440.;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChatRequest {
    chat_id: String,
    /// The one who wrote; `None` in a group or meeting chat.
    person_id: Option<String>,
    name: String,
}

impl ConversationView {
    /// The request the open chat still is, if any.
    pub(super) fn chat_request(&self, cx: &App) -> Option<ChatRequest> {
        if self.draft_active {
            return None;
        }
        let Selection::Chat(chat_id) = &self.current.as_ref()?.selection else {
            return None;
        };
        let state = self.app.read(cx);
        let chat = state
            .sidebar
            .chats
            .iter()
            .find(|chat| &chat.id == chat_id)?;
        if chat.request != Some(true) {
            return None;
        }
        let person_id = is_one_on_one(chat)
            .then(|| first_other_user_id(chat, state.directory.me.as_ref()))
            .flatten();
        if is_one_on_one(chat) && person_id.is_none() {
            return None;
        }
        Some(ChatRequest {
            chat_id: chat_id.clone(),
            person_id: person_id.map(str::to_owned),
            name: chat.display_title(),
        })
    }

    pub(super) fn shows_request_page(&self, request: &ChatRequest) -> bool {
        self.previewed_request.as_deref() != Some(request.chat_id.as_str())
    }

    /// The page in place of the messages.
    pub(super) fn render_request_page(
        &self,
        request: &ChatRequest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        let avatar = person_avatar(
            directory,
            request.person_id.as_deref(),
            &request.name,
            AVATAR_SIZE,
        );
        let title = request_title(directory, request);
        let chat_id = request.chat_id.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(20.))
            .px(px(16.))
            .child(avatar)
            .child(
                v_flex()
                    .items_center()
                    .gap(px(8.))
                    .max_w(px(TEXT_WIDTH))
                    .text_center()
                    .child(
                        div()
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text())
                            .child(title),
                    )
                    .child(warning()),
            )
            .child(
                Button::new("request-preview")
                    .label(tr("conversation.request.preview"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.previewed_request = Some(chat_id.clone());
                        cx.notify();
                    })),
            )
            .child(request_buttons(request, cx))
            .into_any_element()
    }

    /// The bar in place of the composer while the messages are only looked at.
    pub(super) fn render_request_bar(
        &self,
        request: &ChatRequest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .my(px(12.))
            .p(px(12.))
            .gap(px(16.))
            .items_center()
            .rounded(px(10.))
            .bg(theme::surface())
            .child(div().flex_1().min_w_0().child(warning()))
            .child(request_buttons(request, cx))
            .into_any_element()
    }

    fn ask_request(
        &mut self,
        request: ChatRequest,
        accept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let app = self.app.clone();
        let (title, text, confirm) = match (accept, request.person_id.is_some()) {
            (true, _) => ("accept_title", "accept_text", "accept_confirm"),
            (false, true) => ("block_title", "block_text", "block"),
            (false, false) => ("leave_title", "leave_text", "leave"),
        };
        let key = |name: &str| tr(&format!("conversation.request.{name}"));
        let (title, text, confirm) = (key(title), key(text), key(confirm));
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (app, request) = (app.clone(), request.clone());
            let cancel = Button::new("request-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let button = Button::new("request-confirm").label(confirm.clone());
            let button = if accept {
                button.primary()
            } else {
                button.danger()
            };
            let confirm = button.on_click(move |_, window, cx| {
                app.update(cx, |state, cx| {
                    match (accept, request.person_id.as_deref()) {
                        (true, person_id) => state.accept_chat(&request.chat_id, person_id, cx),
                        (false, Some(person_id)) => {
                            state.block_chat_person(&request.chat_id, person_id, cx)
                        }
                        (false, None) => state.leave_chat(&request.chat_id, cx),
                    }
                });
                window.close_dialog(cx);
            });
            alert
                .title(title.clone())
                .description(text.clone())
                .footer(DialogFooter::new().child(cancel).child(confirm))
                .on_ok(|_, _, _| false)
        });
    }
}

fn request_title(directory: &Directory, request: &ChatRequest) -> String {
    let Some(person_id) = &request.person_id else {
        return tr_with(
            "conversation.request.group_title",
            &[("name", &request.name)],
        );
    };
    let key = if directory.is_external(person_id) {
        "conversation.request.external_title"
    } else {
        "conversation.request.title"
    };
    tr_with(key, &[("name", &request.name)])
}

fn warning() -> Div {
    div()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
        .child(tr("conversation.request.warning"))
}

fn request_buttons(request: &ChatRequest, cx: &mut Context<ConversationView>) -> Div {
    let refuse = match request.person_id {
        Some(_) => "conversation.request.block",
        None => "conversation.request.leave",
    };
    let (refused, accepted) = (request.clone(), request.clone());
    h_flex()
        .flex_none()
        .gap(px(8.))
        .child(
            Button::new("request-refuse")
                .label(tr(refuse))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_request(refused.clone(), false, window, cx)
                })),
        )
        .child(
            Button::new("request-accept")
                .label(tr("conversation.request.accept"))
                .primary()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_request(accepted.clone(), true, window, cx)
                })),
        )
}

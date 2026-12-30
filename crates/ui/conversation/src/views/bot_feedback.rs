//! Below an answer of a bot that asks whether it was good.
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{BotReaction, FeedbackForm};

use super::widgets::icon;
use crate::app_state::AppHandle;
use crate::bot_feedback::feedback_key;
use crate::i18n::tr;
use crate::rows::MessageRow;
use crate::theme;

pub const FEEDBACK_TAG: &str = "message-bot-feedback";
const BUTTON_SIZE: f32 = 24.;
const ICON_SIZE: f32 = 14.;
/// Over the space around the icon in its button, so the first icon starts where the text does.
const FIRST_ICON_SHIFT: f32 = (ICON_SIZE - BUTTON_SIZE) / 2.;

pub(super) fn feedback_form(row: &MessageRow) -> Option<FeedbackForm> {
    let notes = row.bot_notes.as_ref().filter(|_| !row.deleted)?;
    notes.feedback
}

pub(super) fn feedback_buttons(row: &MessageRow, cx: &App) -> Option<Div> {
    let form = feedback_form(row)?;
    let cards = &cx.global::<AppHandle>().0.read(cx).cards;
    let rated = cards.rating(&row.conversation_id, &row.key);
    let busy = cards.is_busy(&feedback_key(&row.key));
    let button = |reaction: BotReaction, name: &str, symbol: IconName| {
        let label = tr(name);
        let chosen = rated == Some(reaction);
        let color = if chosen {
            theme::accent_text()
        } else {
            theme::text_muted()
        };
        let (conversation, message) = (row.conversation_id.clone(), row.key.clone());
        let (application, author) = (row.application_id.clone(), row.author.clone());
        div()
            .id(ElementId::Name(format!("{message}-{name}").into()))
            .size(px(BUTTON_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .button_named(label.clone())
            .aria_toggled(chosen.into())
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .child(icon(symbol, ICON_SIZE, color))
            .when(busy, |button| button.opacity(0.5))
            .when(!busy, |button| {
                button
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::row_hover()))
                    .on_press(move |_, _, cx| {
                        cx.stop_propagation();
                        let state = cx.global::<AppHandle>().0.clone();
                        state.update(cx, |state, cx| {
                            state.rate_bot_answer(
                                &conversation,
                                &message,
                                application.as_deref(),
                                &author,
                                form,
                                reaction,
                                cx,
                            )
                        });
                    })
            })
    };
    Some(
        h_flex()
            .debug_selector(|| FEEDBACK_TAG.into())
            .flex_none()
            .relative()
            .left(px(FIRST_ICON_SHIFT))
            .gap(px(2.))
            .child(button(
                BotReaction::Like,
                "message_row.feedback_like",
                IconName::ThumbsUp,
            ))
            .child(button(
                BotReaction::Dislike,
                "message_row.feedback_dislike",
                IconName::ThumbsDown,
            )),
    )
}

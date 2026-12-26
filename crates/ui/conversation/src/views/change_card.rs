use std::rc::Rc;

use chrono::Utc;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use mcp::ChangeProposal;

use super::proposal_card::{CARD_MARGIN_BOTTOM, CARD_MARGIN_X};
use super::proposal_parts::{CardAction, age_label, card_button};
use crate::agent_api::changes;
use crate::i18n::tr;
use crate::theme;

pub const CHANGE_CARD: &str = "conversation/change-card";
const CARD_PADDING: f32 = 12.;
const CARD_GAP: f32 = 8.;
const CARD_RADIUS: f32 = 10.;

/// What waits for the user in this chat: a new name, other people in it, or leaving it.
pub fn change_cards(conversation_id: &str, cx: &App) -> Vec<AnyElement> {
    changes::pending_in(conversation_id, cx)
        .iter()
        .map(|proposal| {
            card(proposal)
                .id(SharedString::from(proposal.id.clone()))
                .into_any_element()
        })
        .collect()
}

fn card(proposal: &ChangeProposal) -> Div {
    let (accept_id, discard_id) = (proposal.id.clone(), proposal.id.clone());
    let accept: CardAction = Rc::new(move |_, cx| changes::accept(&accept_id, cx));
    let discard: CardAction = Rc::new(move |_, cx| changes::discard(&discard_id, cx));
    v_flex()
        .flex_none()
        .mx(px(CARD_MARGIN_X))
        .mb(px(CARD_MARGIN_BOTTOM))
        .p(px(CARD_PADDING))
        .gap(px(CARD_GAP))
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(|| CHANGE_CARD.into())
        .child(
            h_flex()
                .w_full()
                .items_baseline()
                .text_size(theme::text_small())
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::accent_text())
                        .child(changes::header(proposal)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::text_faint())
                        .child(format!(" - {}", age_label(proposal.created_at, Utc::now()))),
                ),
        )
        .children(changes::detail(&proposal.change).map(|detail| {
            div()
                .w_full()
                .whitespace_normal()
                .text_size(theme::text_body())
                .child(detail)
        }))
        .children(changes::note(&proposal.change).map(|note| {
            div()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(note)
        }))
        .child(
            h_flex()
                .pt(px(2.))
                .gap(px(8.))
                .child(card_button(
                    "change-accept",
                    changes::action_label(&proposal.change),
                    theme::accent(),
                    theme::on_accent(),
                    accept,
                ))
                .child(card_button(
                    "change-discard",
                    tr("proposal.discard"),
                    theme::surface_raised(),
                    theme::text(),
                    discard,
                )),
        )
}

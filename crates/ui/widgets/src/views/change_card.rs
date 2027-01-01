use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::spoken::{SpokenControl as _, read_text};
use chrono::Utc;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use mcp::ChangeProposal;
use store::Store;

use super::proposal_parts::{CardAction, age_label, card_button};
use crate::agent_api::changes;
use crate::i18n::tr;
use crate::theme;

pub const CHANGE_CARD: &str = "conversation/change-card";
const CARD_PADDING: f32 = 12.;
const CARD_GAP: f32 = 8.;
const CARD_RADIUS: f32 = 10.;

/// What waits for the user in this chat, or with an empty id of their own status.
pub fn change_cards(
    store: &Arc<Store>,
    conversation_id: &str,
    (margin_x, margin_bottom): (f32, f32),
    cx: &App,
) -> Vec<AnyElement> {
    changes::pending_in(store, conversation_id, cx)
        .iter()
        .map(|proposal| {
            card(store, proposal)
                .mx(px(margin_x))
                .mb(px(margin_bottom))
                .id(SharedString::from(proposal.id.clone()))
                .group_named(changes::header(proposal))
                .into_any_element()
        })
        .collect()
}

fn card(store: &Arc<Store>, proposal: &ChangeProposal) -> Div {
    let (accept_store, discard_store) = (store.clone(), store.clone());
    let (accept_id, discard_id) = (proposal.id.clone(), proposal.id.clone());
    let accept: CardAction = Rc::new(move |_, cx| changes::accept(&accept_store, &accept_id, cx));
    let discard: CardAction =
        Rc::new(move |_, cx| changes::discard(&discard_store, &discard_id, cx));
    let title = changes::header(proposal);
    let age = format!(" - {}", age_label(proposal.created_at, Utc::now()));
    v_flex()
        .flex_none()
        .p(px(CARD_PADDING))
        .gap(px(CARD_GAP))
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(|| CHANGE_CARD.into())
        .child(
            h_flex()
                .id("change-title")
                .heading_reading(format!("{title}{age}"))
                .w_full()
                .items_baseline()
                .text_size(theme::text_small())
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::accent_text())
                        .child(title),
                )
                .child(div().flex_none().text_color(theme::text_faint()).child(age)),
        )
        .children(changes::detail(&proposal.change).map(|detail| {
            read_text("change-detail", detail)
                .w_full()
                .whitespace_normal()
                .text_size(theme::text_body())
        }))
        .children(changes::note(&proposal.change).map(|note| {
            read_text("change-note", note)
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
        }))
        .child(
            h_flex()
                .pt(px(2.))
                .gap(px(8.))
                .child(card_button(
                    "change-accept",
                    changes::button_label(&proposal.change),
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

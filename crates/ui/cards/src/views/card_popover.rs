//! `Action.Popover`: a button of a card that opens a panel over it.

use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Selectable, v_flex};
use gpui_kit::*;
use teams_core::AdaptiveCard;

use super::adaptive_card::{CardContext, items_view};
use crate::app_state::AppHandle;

const PANEL_WIDTH: f32 = 320.;
const PANEL_MAX_HEIGHT: f32 = 480.;
const PANEL_PADDING: f32 = 12.;

pub(super) fn popover_button(
    button_id: &str,
    button: Stateful<Div>,
    card: &AdaptiveCard,
    max_width: Option<f32>,
    context: &CardContext,
) -> AnyElement {
    let panel_id = format!("{button_id}-popover");
    let id = panel_id.clone();
    let card = card.clone();
    let width = max_width.unwrap_or(PANEL_WIDTH).min(context.content_width);
    let nested = context.nested(&card);
    let scope = nested.scope.clone();
    let (share, root_key) = (nested.share, nested.root_key);
    let (visibility, inputs) = (nested.initial_visibility, nested.inputs);
    let (width_class, source_name) = (nested.width_class, nested.source_name);
    Popover::new(ElementId::Name(panel_id.into()))
        .anchor(Anchor::TopLeft)
        .p(px(PANEL_PADDING))
        .trigger(PopoverTrigger {
            button,
            selected: false,
        })
        .content(move |_, _, cx| {
            let cx: &App = cx;
            let context = CardContext {
                cx,
                scope: &scope,
                state: &cx.global::<AppHandle>().0.read(cx).cards,
                share: share.clone(),
                root_key: root_key.clone(),
                initial_visibility: visibility.clone(),
                inputs: inputs.clone(),
                width_class,
                content_width: width,
                source_name: source_name.clone(),
            };
            v_flex()
                .id("card-popover")
                .w(px(width))
                .max_h(px(PANEL_MAX_HEIGHT))
                .overflow_y_scroll()
                .child(items_view(&card.items, &id, &context, false))
        })
        .into_any_element()
}

#[derive(IntoElement)]
struct PopoverTrigger {
    button: Stateful<Div>,
    selected: bool,
}

impl Selectable for PopoverTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for PopoverTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.button
    }
}

//! `Action.Popover`: a button of a card that opens a panel over it.

use std::cell::Cell;
use std::rc::Rc;

use app_ui_kit::key_stops::{StopArea, StopScroll, key_stop, key_stops_wanted, with_key_stops};
use app_ui_kit::spoken::{joined, open_words};
use gpui_kit::base::actions::Confirm;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Selectable, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::AdaptiveCard;

use super::adaptive_card::{CardContext, items_view};
use crate::app_state::AppHandle;

const CARD_POPOVER_TAG: &str = "card-popover";
const PANEL_WIDTH: f32 = 320.;
const PANEL_MAX_HEIGHT: f32 = 480.;
const PANEL_PADDING: f32 = 12.;

/// A button of the card with its name for a screen reader.
pub(super) struct CardButton {
    pub(super) button: Stateful<Div>,
    pub(super) name: String,
}

pub(super) fn popover_button(
    button_id: &str,
    button: CardButton,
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
    let is_open = Rc::new(Cell::new(false));
    let is_key_stop = key_stops_wanted();
    Popover::new(ElementId::Name(panel_id.into()))
        .accessibility_label(button.name.clone())
        .on_open_change({
            let is_open = is_open.clone();
            move |open, _, _| is_open.set(*open)
        })
        .anchor(Anchor::TopLeft)
        .p(px(PANEL_PADDING))
        .trigger(PopoverTrigger {
            id: ElementId::Name(format!("{button_id}-focus").into()),
            button,
            selected: false,
            is_open,
            is_key_stop,
        })
        .content(move |_, window, cx| {
            let scroll =
                window.use_keyed_state(format!("{id}-scroll"), cx, |_, _| StopScroll::default());
            let scroll = scroll.read(cx).clone();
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
                lines: Rc::default(),
                controls: Rc::default(),
                // Teams does not look into popovers.
                changes: None,
            };
            let (items, told) = with_key_stops(is_key_stop, || {
                context.told_by(|| items_view(&card.items, &id, &context, false))
            });
            v_flex()
                .id(CARD_POPOVER_TAG)
                .debug_selector(|| CARD_POPOVER_TAG.into())
                .w(px(width))
                .max_h(px(PANEL_MAX_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&scroll.handle)
                .role(Role::Group)
                .aria_label(told.words)
                .map(|panel| match is_key_stop {
                    true => panel.child(scroll.content(items).child(StopArea::default().ring())),
                    false => panel.child(items),
                })
        })
        .into_any_element()
}

#[derive(IntoElement)]
struct PopoverTrigger {
    id: ElementId,
    button: CardButton,
    selected: bool,
    /// Whether the panel is open now, also when no frame has shown it yet.
    is_open: Rc<Cell<bool>>,
    is_key_stop: bool,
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let CardButton { button, name } = self.button;
        if !window.is_a11y_active() && !self.is_key_stop {
            return button;
        }
        let focus = window.use_keyed_state(self.id, cx, |_, cx| cx.focus_handle());
        let focus = focus.read(cx).clone().tab_stop(self.is_key_stop);
        let button = button
            .track_focus(&focus)
            .when(self.is_key_stop, key_stop)
            .aria_label(joined([name, open_words(self.selected)]))
            .aria_expanded(self.selected);
        self.is_open.set(self.selected);
        opened_on_request(button, self.selected, self.is_open, focus)
    }
}

/// The popover opens and closes on mouse down, which a screen reader can't send. Its request goes
/// the way of the Enter key on this button, unless the panel already is as asked.
fn opened_on_request(
    button: Stateful<Div>,
    open: bool,
    is_open: Rc<Cell<bool>>,
    focus: FocusHandle,
) -> Stateful<Div> {
    let press = Rc::new(move |window: &mut Window, cx: &mut App| {
        let asked = !open;
        if is_open.get() == asked {
            return;
        }
        if open {
            // The popover ignores Enter while the focus is in its panel.
            window.focus(&focus, cx);
        }
        focus.dispatch_action(&Confirm { secondary: false }, window, cx);
    });
    let request = match open {
        true => AccessibleAction::Collapse,
        false => AccessibleAction::Expand,
    };
    [AccessibleAction::Click, request]
        .into_iter()
        .fold(button, |button, action| {
            let press = press.clone();
            button.on_a11y_action(action, move |_, window, cx| press(window, cx))
        })
}

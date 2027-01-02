use crate::i18n::{tr, tr_with};
use crate::views::image_memory::{bounded, cached_image};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl, joined, open_words};
use gpui_kit::component::tooltip::{PopupTriggerTooltip as _, Tooltip};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    AdaptiveCard, CardAction, CardActionKind, CardArrangement, CardChart, CardColumn, CardElement,
    CardFact, CardImage, CardInput, CardItem, CardSpacing, CardText, ColumnWidth, ContainerLayout,
    ContainerStyle, HorizontalAlignment, ImageSize, RatingDisplay, Span, TextColor, TextSize,
    VerticalAlignment, WidthClass, split_overflow,
};

use super::card_arrangement::arranged_items;
use super::card_carousel::carousel_view;
use super::card_chart::chart_view;
use super::card_code_block::code_block_view;
use super::card_icon::{action_icon_view, icon_view};
use super::card_input::{input_view, rating_display_view};
use super::card_media::media_view;
use super::card_people::people_view;
use super::card_popover::{CardButton, popover_button};
use super::card_table::table_view;
use super::card_widgets::{
    badge_view, compound_button_view, leading, progress_bar_view, progress_ring_view,
};
use super::image_menu::{ImageShare, with_card_image_menu};
use super::widgets::symbol;
use crate::app_state::{AppHandle, AppState};
use crate::card_state::{ActionPhase, CardScope, CardState, Surface};
use crate::notice::truncated;
use crate::render::{has_links, layout_card_blocks, render_blocks};
use crate::theme;

const CARD_WIDTH: f32 = 480.;
const CARD_FULL_WIDTH: f32 = 720.;
const CARD_PADDING: f32 = 12.;
const CARD_RADIUS: f32 = 10.;
const CARD_BORDER_WIDTH: f32 = 1.;
const COLUMN_GAP: f32 = 8.;
const SEPARATOR_PADDING: f32 = 8.;
const ACTION_GAP: f32 = 8.;
const ACTION_RADIUS: f32 = 6.;
const ACTION_TEXT_SIZE: f32 = 13.;
const ACTION_DISABLED_OPACITY: f32 = 0.5;
const ACTION_BUSY_OPACITY: f32 = 0.6;
const ACTION_CHECK_SIZE: f32 = 14.;
const ACTION_ICON_GAP: f32 = 4.;
const NOTE_TEXT_SIZE: f32 = 12.;
const FACT_TITLE_WIDTH: f32 = 96.;
const FACT_GAP: f32 = 2.;
const CONTAINER_PADDING: f32 = 8.;
const CONTAINER_RADIUS: f32 = 6.;
const CONTAINER_TINT: f32 = 0.16;
const TEXT_LINE_HEIGHT: f32 = 1.35;
const IMAGE_RADIUS: f32 = 4.;
const IMAGE_SET_GAP: f32 = 6.;
const SMALL_IMAGE: f32 = 40.;
const MEDIUM_IMAGE: f32 = 80.;
const LARGE_IMAGE: f32 = 160.;
/// Height of an image whose own size is not known yet: a thin neutral strip, so the card barely moves once the picture arrives.
const IMAGE_PENDING_HEIGHT: f32 = 16.;
/// Tallest an image without a fixed height may grow, so a very tall picture from a bot cannot stretch the row.
const IMAGE_MAX_AUTO_HEIGHT: f32 = CARD_FULL_WIDTH;
const EXTERNAL_IMAGE_SCHEMES: [&str; 1] = ["https://"];
const ACTION_OVERFLOW_LABEL: &str = "...";
const OVERFLOW_PANEL_PADDING: f32 = 4.;
const SELECT_TINT: f32 = 0.07;
const AREA_NAME_LIMIT: usize = 120;

pub(super) type ClickHandler = Rc<dyn Fn(&mut App)>;

pub(super) struct CardContext<'a> {
    pub(super) cx: &'a App,
    pub(super) scope: &'a CardScope,
    pub(super) state: &'a CardState,
    pub(super) share: Option<ImageShare>,
    pub(super) root_key: String,
    pub(super) initial_visibility: Rc<HashMap<String, bool>>,
    pub(super) inputs: Vec<CardInput>,
    pub(super) width_class: WidthClass,
    /// Width inside the card's padding: what a stretched picture fills.
    pub(super) content_width: f32,
    pub(super) source_name: Option<String>,
    /// The text of the elements built so far, for a screen reader.
    pub(super) lines: Rc<RefCell<Vec<String>>>,
    /// The elements built so far that have something to press or to fill in.
    pub(super) controls: Rc<Cell<usize>>,
    pub(super) card: &'a AdaptiveCard,
    pub(super) card_path: Vec<usize>,
}

/// What was drawn, for a screen reader.
pub(super) struct Told {
    pub(super) words: String,
    has_controls: bool,
}

impl<'a> CardContext<'a> {
    fn new(
        card: &'a AdaptiveCard,
        scope: &'a CardScope,
        share: Option<ImageShare>,
        cx: &'a App,
    ) -> Self {
        let app = cx.global::<AppHandle>().0.read(cx);
        CardContext {
            cx,
            scope,
            state: &app.cards,
            share: share.filter(|_| !app.mode.read_only),
            root_key: scope.card_key(),
            initial_visibility: Rc::new(card.element_visibility()),
            inputs: card.own_inputs(),
            width_class: WidthClass::from_pixels(card_width(card)),
            content_width: content_width(card),
            source_name: cx
                .global::<AppHandle>()
                .0
                .read(cx)
                .card_source_name(&scope.conversation_id, card),
            lines: Rc::default(),
            controls: Rc::default(),
            card,
            card_path: Vec::new(),
        }
    }

    pub(super) fn nested(
        &self,
        card: &'a AdaptiveCard,
        owner_action: &CardAction,
    ) -> CardContext<'a> {
        let mut inputs = self.inputs.clone();
        inputs.extend(card.own_inputs());
        let mut card_path = self.card_path.clone();
        if let Some(index) = self
            .card
            .all_actions()
            .iter()
            .position(|&a| std::ptr::eq(a, owner_action))
        {
            card_path.push(index);
        }
        CardContext {
            cx: self.cx,
            scope: self.scope,
            state: self.state,
            share: self.share.clone(),
            root_key: self.root_key.clone(),
            initial_visibility: self.initial_visibility.clone(),
            inputs,
            width_class: self.width_class,
            content_width: self.content_width,
            source_name: self.source_name.clone(),
            lines: Rc::clone(&self.lines),
            controls: Rc::clone(&self.controls),
            card,
            card_path,
        }
    }

    pub(super) fn nested_popover(&self, card: &'a AdaptiveCard) -> CardContext<'a> {
        let mut inputs = self.inputs.clone();
        inputs.extend(card.own_inputs());
        CardContext {
            cx: self.cx,
            scope: self.scope,
            state: self.state,
            share: self.share.clone(),
            root_key: self.root_key.clone(),
            initial_visibility: self.initial_visibility.clone(),
            inputs,
            width_class: self.width_class,
            content_width: self.content_width,
            source_name: self.source_name.clone(),
            lines: Rc::clone(&self.lines),
            controls: Rc::clone(&self.controls),
            card,
            card_path: self.card_path.clone(),
        }
    }

    pub(super) fn visible(&self, id: Option<&String>, initial: bool) -> bool {
        match id {
            Some(id) => self
                .state
                .is_visible(&format!("{}/{id}", self.root_key), initial),
            None => initial,
        }
    }

    pub(super) fn element_text(&self, id: Option<&String>) -> Option<&str> {
        let id = id?;
        self.state.element_text(&format!("{}/{id}", self.root_key))
    }

    pub(super) fn action_enabled(&self, id: Option<&String>, initial: bool) -> bool {
        match id {
            Some(id) => self
                .state
                .is_action_enabled(&format!("{}/{id}", self.root_key), initial),
            None => initial,
        }
    }

    pub(super) fn action_title<'b>(&'b self, id: Option<&String>, initial: &'b str) -> &'b str {
        id.and_then(|id| self.state.action_title(&format!("{}/{id}", self.root_key)))
            .unwrap_or(initial)
    }

    pub(super) fn action_tooltip(
        &self,
        id: Option<&String>,
        initial: Option<&str>,
    ) -> Option<String> {
        id.and_then(|id| {
            self.state
                .action_tooltip(&format!("{}/{id}", self.root_key))
        })
        .map(str::to_owned)
        .or_else(|| initial.map(str::to_owned))
    }

    /// Adds what is drawn to the text of the card.
    pub(super) fn tell(&self, add: impl FnOnce(&mut Vec<String>)) {
        add(&mut self.lines.borrow_mut());
    }

    fn count_control(&self) {
        self.controls.set(self.controls.get() + 1);
    }

    /// What `build` draws, with what a screen reader hears about it.
    pub(super) fn told_by<T>(&self, build: impl FnOnce() -> T) -> (T, Told) {
        let (lines, controls) = (self.lines.borrow().len(), self.controls.get());
        let built = build();
        let told = Told {
            words: self.lines.borrow()[lines..].join(", "),
            has_controls: self.controls.get() > controls,
        };
        (built, told)
    }
}

/// What a screen reader hears about the cards of a message.
pub fn cards_text(
    cards: &[AdaptiveCard],
    conversation_id: &str,
    message_id: &str,
    cx: &App,
) -> Vec<String> {
    let scopes = (0..).map(|index| CardScope::message(conversation_id, message_id, index));
    let texts = cards.iter().zip(scopes);
    texts
        .map(|(card, scope)| card_text(card, &scope, cx))
        .collect()
}

/// The text a card shows now. The card is built for it, so the text follows what its buttons have
/// shown, hidden and opened, and the page and the width that are drawn.
pub(super) fn card_text(card: &AdaptiveCard, scope: &CardScope, cx: &App) -> String {
    let context = CardContext::new(card, scope, None, cx);
    let id = scope.card_key();
    context.tell(|lines| lines.extend(context.source_name.as_deref().map(via_app)));
    aligned_body(&card.items, &id, &context, &card.layout, true);
    card_actions(card, &id, &context);
    context.tell(|lines| lines.extend(context.state.note(&id).map(str::to_owned)));
    context.lines.borrow().join("\n")
}

fn via_app(source: &str) -> String {
    tr_with("card.via_app", &[("app", source)])
}

pub fn cards_view(
    cards: &[AdaptiveCard],
    conversation_id: &str,
    message_id: &str,
    share: Option<ImageShare>,
    cx: &App,
) -> Vec<AnyElement> {
    cards
        .iter()
        .enumerate()
        .map(|(index, card)| {
            let scope = CardScope::message(conversation_id, message_id, index);
            card_view(card, &scope, share.clone(), cx)
        })
        .collect()
}

pub fn ensure_cards_inputs(
    app: &Entity<AppState>,
    cards: &[AdaptiveCard],
    conversation_id: &str,
    message_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    if cards.is_empty() {
        return;
    }
    app.update(cx, |state, cx| {
        state.request_chat_apps(conversation_id, cx);
        for (index, card) in cards.iter().enumerate() {
            let scope = CardScope::message(conversation_id, message_id, index);
            state.request_avatars(card.person_ids(), cx);
            state.ensure_card_inputs(&scope, card, window, cx);
        }
    });
}

pub fn request_card_refreshes(
    app: &Entity<AppState>,
    cards: &[AdaptiveCard],
    conversation_id: &str,
    message_id: &str,
    cx: &mut App,
) {
    if cards.iter().all(|card| card.refresh.is_none()) {
        return;
    }
    app.update(cx, |state, cx| {
        state.request_card_refreshes(conversation_id, message_id, cards, cx)
    });
}

pub fn card_view(
    card: &AdaptiveCard,
    scope: &CardScope,
    share: Option<ImageShare>,
    cx: &App,
) -> AnyElement {
    let context = CardContext::new(card, scope, share, cx);
    let id = scope.card_key();
    let note = context.state.note(&id).map(str::to_owned);
    let select_handler = card
        .select_action
        .as_ref()
        .filter(|action| action.is_clickable())
        .and_then(|action| {
            let handler = click_handler(action, &format!("{id}-select"), None, &context)?;
            Some((action, handler))
        });
    let ((body, actions), told) = context.told_by(|| {
        let body = aligned_body(&card.items, &id, &context, &card.layout, true);
        (body, card_actions(card, &id, &context))
    });
    v_flex()
        .id(ElementId::Name(format!("{id}-root").into()))
        .relative()
        .map(|root| match scope.surface {
            Surface::Dialog => root.w_full(),
            Surface::Message => root.w(px(card_width(card))),
        })
        .max_w(relative(1.))
        .p(px(CARD_PADDING))
        .rounded(px(CARD_RADIUS))
        .bg(theme::surface())
        .border(px(CARD_BORDER_WIDTH))
        .border_color(theme::border())
        .text_color(theme::text_strong())
        .when_some(select_handler, |root, (action, handler)| {
            root.cursor_pointer()
                .hover(|root| root.bg(theme::row_hover()))
                .area_named(action, &told)
                .on_press(move |_, _, cx| {
                    cx.stop_propagation();
                    handler(cx)
                })
        })
        .when_some(card.layout.background_image.clone(), |root, url| {
            root.child(background_layer(&url, CARD_RADIUS, cx))
        })
        .when_some(context.source_name.clone(), |root, source| {
            root.child(
                div()
                    .text_size(px(NOTE_TEXT_SIZE))
                    .text_color(theme::text_muted())
                    .child(via_app(&source)),
            )
        })
        .child(body)
        .children(actions)
        .when_some(note, |card_element, note| {
            card_element.child(
                div()
                    .mt(px(spacing_pixels(CardSpacing::Default)))
                    .text_size(px(NOTE_TEXT_SIZE))
                    .text_color(theme::text_muted())
                    .child(note),
            )
        })
        .into_any_element()
}

fn card_actions(card: &AdaptiveCard, id: &str, context: &CardContext) -> Option<Div> {
    let mut actions = card.actions.iter();
    let any_shown = actions.any(|action| context.visible(action.id.as_ref(), action.visible));
    any_shown.then(|| {
        context.count_control();
        div()
            .mt(px(spacing_pixels(CardSpacing::Default)))
            .child(actions_view(
                &card.actions,
                &format!("{id}-actions"),
                context,
            ))
    })
}

fn card_width(card: &AdaptiveCard) -> f32 {
    if card.full_width {
        CARD_FULL_WIDTH
    } else {
        CARD_WIDTH
    }
}

fn content_width(card: &AdaptiveCard) -> f32 {
    card_width(card) - 2. * CARD_PADDING
}

fn background_layer(url: &str, radius: f32, cx: &App) -> AnyElement {
    let state = cx.global::<AppHandle>().0.read(cx);
    let Some(entry) = state.directory.image(url) else {
        return div().into_any_element();
    };
    div()
        .absolute()
        .inset_0()
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(bounded(entry.path.clone()))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(|| div().into_any_element())
                .with_fallback(|| div().into_any_element()),
        )
        .into_any_element()
}

fn aligned_body(
    items: &[CardItem],
    id: &str,
    context: &CardContext,
    layout: &ContainerLayout,
    top_level: bool,
) -> Div {
    let body = match CardArrangement::pick(&layout.arrangements, context.width_class) {
        Some(arrangement) => {
            v_flex()
                .w_full()
                .child(arranged_items(arrangement, items, id, context))
        }
        None => items_view(items, id, context, top_level),
    };
    body.when_some(layout.min_height, |body, height| body.min_h(px(height)))
        .map(|body| match layout.vertical_alignment {
            VerticalAlignment::Top => body.justify_start(),
            VerticalAlignment::Center => body.justify_center(),
            VerticalAlignment::Bottom => body.justify_end(),
        })
        .when(layout.rtl && !mirrored(), |body| body.text_right())
}

/// The items to draw, each with its place in the card.
pub(super) fn shown_items<'card>(
    items: &'card [CardItem],
    context: &CardContext,
) -> Vec<(usize, &'card CardItem)> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            context.visible(item.id.as_ref(), item.visible)
                && item
                    .target_width
                    .is_none_or(|target| target.matches(context.width_class))
                && has_shown_content(&item.element, context)
        })
        .collect()
}

pub(super) fn items_view(
    items: &[CardItem],
    id: &str,
    context: &CardContext,
    top_level: bool,
) -> Div {
    let shown = shown_items(items, context);
    let mut column = v_flex().w_full();
    for (position, (index, item)) in shown.iter().enumerate() {
        let item_id = format!("{id}-{index}");
        let first = position == 0;
        let bleed = top_level
            .then(|| bleed_edges(item, first, position + 1 == shown.len()))
            .flatten();
        column = column.child(
            div()
                .map(|wrapper| match bleed {
                    Some(edges) => wrapper
                        .mx(px(-CARD_PADDING))
                        .when(edges.top, |wrapper| wrapper.mt(px(-CARD_PADDING)))
                        .when(edges.bottom, |wrapper| wrapper.mb(px(-CARD_PADDING))),
                    None => wrapper.w_full(),
                })
                .when(item.stretch, |wrapper| wrapper.flex_grow(1.))
                .when(!first && bleed.is_none_or(|edges| !edges.top), |wrapper| {
                    wrapper.mt(px(spacing_pixels(item.spacing)))
                })
                .when(!first && item.separator, |wrapper| {
                    wrapper
                        .pt(px(SEPARATOR_PADDING))
                        .border_t_1()
                        .border_color(theme::border())
                })
                .child(element_view(
                    &item.element,
                    item.id.as_ref(),
                    &item_id,
                    context,
                    bleed,
                )),
        );
    }
    column
}

#[derive(Clone, Copy)]
pub(super) struct BleedEdges {
    top: bool,
    bottom: bool,
}

fn bleed_edges(item: &CardItem, first: bool, last: bool) -> Option<BleedEdges> {
    match &item.element {
        CardElement::Container { layout, .. } if layout.bleed => Some(BleedEdges {
            top: first,
            bottom: last,
        }),
        _ => None,
    }
}

pub(super) fn spacing_pixels(spacing: CardSpacing) -> f32 {
    match spacing {
        CardSpacing::None => 0.,
        CardSpacing::Small => 4.,
        CardSpacing::Default => 8.,
        CardSpacing::Medium => 12.,
        CardSpacing::Large | CardSpacing::Padding => 16.,
        CardSpacing::ExtraLarge => 24.,
    }
}

fn has_controls(element: &CardElement) -> bool {
    match element {
        CardElement::Actions(_)
        | CardElement::Carousel(_)
        | CardElement::CodeBlock(_)
        | CardElement::Input(_)
        | CardElement::Media(_) => true,
        CardElement::People(shown) => shown.people.iter().any(|person| person.user_id.is_some()),
        _ => false,
    }
}

pub(super) fn element_view(
    element: &CardElement,
    element_id: Option<&String>,
    id: &str,
    context: &CardContext,
    bleed: Option<BleedEdges>,
) -> AnyElement {
    let tells_itself = matches!(
        element,
        CardElement::CodeBlock(_) | CardElement::CompoundButton(_)
    );
    if !tells_itself {
        context.tell(|lines| element.push_own_lines(lines));
    }
    if has_controls(element) {
        context.count_control();
    }
    match element {
        CardElement::Text(text) => text_view(text, element_id, id, context),
        CardElement::Image(image) => aligned_image(image, id, context),
        CardElement::ImageSet(images) => {
            h_flex()
                .flex_wrap()
                .gap(px(IMAGE_SET_GAP))
                .children(images.iter().enumerate().map(|(index, image)| {
                    selectable_image(image, &format!("{id}-{index}"), context)
                }))
                .into_any_element()
        }
        CardElement::Columns { columns, layout } => columns_view(columns, layout, id, context),
        CardElement::Container {
            layout,
            items,
            select_action,
        } => selectable(
            || container_view(items, id, context, layout, bleed).into_any_element(),
            select_action.as_ref(),
            id,
            context,
        ),
        CardElement::Facts(facts) => facts_view(facts, id, context),
        CardElement::Media(media) => media_view(media, id, context.cx),
        CardElement::Icon(icon) => select_fitted(
            || icon_view(icon),
            icon.select_action.as_ref(),
            id,
            SelectFit::Content,
            context,
        ),
        CardElement::Table(table) => table_view(table, id, context),
        CardElement::CodeBlock(block) => code_block_view(block, id, context),
        CardElement::Badge(badge) => leading(badge_view(badge, id)),
        CardElement::ProgressBar(bar) => progress_bar_view(bar, id),
        CardElement::ProgressRing(ring) => leading(progress_ring_view(ring, id)),
        CardElement::CompoundButton(button) => compound_button_view(button, id, context),
        CardElement::Carousel(carousel) => carousel_view(carousel, id, context),
        CardElement::Actions(actions) => actions_view(actions, id, context).into_any_element(),
        CardElement::Input(input) => input_view(
            input,
            context.scope,
            context.state,
            &context.inputs,
            context.cx,
            context.source_name.as_deref(),
        ),
        CardElement::Rating(display) => {
            context.tell(|lines| lines.push(rating_text(display)));
            rating_display_view(display)
        }
        CardElement::Chart(chart) => {
            context.tell(|lines| lines.extend(chart_text(chart)));
            chart_view(chart)
        }
        CardElement::People(shown) => people_view(shown, id, context),
    }
}

/// "4.5/5 (12)": the stars are drawn, so the most there can be is said too.
fn rating_text(display: &RatingDisplay) -> String {
    let count = display.count.map(|count| format!(" ({count})"));
    let count = count.unwrap_or_default();
    format!("{:.1}/{}{count}", display.value, display.max)
}

/// The title and the legend. The values are only painted.
fn chart_text(chart: &CardChart) -> Vec<String> {
    let mut lines: Vec<String> = chart.title.clone().into_iter().collect();
    if chart.show_legend {
        lines.extend(chart.legend_entries().into_iter().map(|(label, _)| label));
    }
    lines.retain(|line| !line.is_empty());
    lines
}

pub(super) fn container_view(
    items: &[CardItem],
    id: &str,
    context: &CardContext,
    layout: &ContainerLayout,
    bleed: Option<BleedEdges>,
) -> Div {
    let tint = container_tint(layout.style);
    let padded = tint.is_some() || layout.border || layout.background_image.is_some();
    let radius = px(container_radius(layout));
    let inset = |edge: bool| {
        if edge {
            CARD_PADDING
        } else if padded {
            CONTAINER_PADDING
        } else {
            0.
        }
    };
    v_flex()
        .w_full()
        .relative()
        .map(|container| match bleed {
            Some(edges) => container
                .px(px(CARD_PADDING))
                .pt(px(inset(edges.top)))
                .pb(px(inset(edges.bottom)))
                .when(edges.top, |container| {
                    container.rounded_t(px(CARD_RADIUS - CARD_BORDER_WIDTH))
                })
                .when(edges.bottom, |container| {
                    container.rounded_b(px(CARD_RADIUS - CARD_BORDER_WIDTH))
                }),
            None => container.when(padded, |container| {
                container.p(px(CONTAINER_PADDING)).rounded(radius)
            }),
        })
        .when(layout.border, |container| {
            container
                .border_1()
                .border_color(container_border(layout.style))
        })
        .when_some(tint, |container, tint| container.bg(tint))
        .when_some(layout.background_image.clone(), |container, url| {
            container.child(background_layer(&url, CONTAINER_RADIUS, context.cx))
        })
        .child(aligned_body(items, id, context, layout, false))
}

/// A border without `roundedCorners` has square corners in Teams. An area with only a colour stays round.
fn container_radius(layout: &ContainerLayout) -> f32 {
    if layout.border && !layout.rounded {
        0.
    } else {
        CONTAINER_RADIUS
    }
}

fn container_border(style: ContainerStyle) -> Hsla {
    match style {
        ContainerStyle::Default | ContainerStyle::Emphasis => theme::border_strong(),
        ContainerStyle::Accent => theme::accent(),
        ContainerStyle::Good => theme::green(),
        ContainerStyle::Warning => theme::amber(),
        ContainerStyle::Attention => theme::red(),
    }
}

pub(super) fn container_tint(style: ContainerStyle) -> Option<Hsla> {
    match style {
        ContainerStyle::Default => None,
        ContainerStyle::Emphasis => Some(theme::surface_raised()),
        ContainerStyle::Accent => Some(theme::accent().opacity(CONTAINER_TINT)),
        ContainerStyle::Good => Some(theme::green().opacity(CONTAINER_TINT)),
        ContainerStyle::Warning => Some(theme::amber().opacity(CONTAINER_TINT)),
        ContainerStyle::Attention => Some(theme::red().opacity(CONTAINER_TINT)),
    }
}

fn text_size(size: TextSize) -> f32 {
    match size {
        TextSize::Small => 11.5,
        TextSize::Default => 13.5,
        TextSize::Medium => 15.,
        TextSize::Large => 17.5,
        TextSize::ExtraLarge => 21.,
    }
}

fn text_color(text: &CardText) -> Hsla {
    card_color(text.color, text.subtle)
}

pub(super) fn card_color(color: TextColor, subtle: bool) -> Hsla {
    match color {
        TextColor::Accent => theme::accent_text(),
        TextColor::Good => theme::green(),
        TextColor::Warning => theme::amber(),
        TextColor::Attention => theme::red_soft(),
        TextColor::Default | TextColor::Dark | TextColor::Light if subtle => theme::text_muted(),
        TextColor::Default | TextColor::Dark | TextColor::Light => theme::text_strong(),
    }
}

fn text_view(
    text: &CardText,
    element_id: Option<&String>,
    id: &str,
    context: &CardContext,
) -> AnyElement {
    div()
        .w_full()
        .min_w(px(0.))
        .text_size(px(text_size(text.size)))
        .line_height(relative(TEXT_LINE_HEIGHT))
        .text_color(text_color(text))
        .when(text.bold, |element| {
            element.font_weight(FontWeight::SEMIBOLD)
        })
        .when(text.monospace, |element| {
            element.font_family(context.cx.theme().mono_font_family.clone())
        })
        .map(|element| match text.alignment {
            Some(HorizontalAlignment::Left) => element.text_left(),
            Some(HorizontalAlignment::Center) => element.text_center(),
            Some(HorizontalAlignment::Right) => element.text_right(),
            None => element,
        })
        .map(|element| match (text.wrap, text.max_lines) {
            _ if text.has_code() => element,
            (false, _) => element
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis(),
            (true, Some(lines)) => element.text_ellipsis().line_clamp(lines),
            (true, None) => element,
        })
        .child(match context.element_text(element_id) {
            Some(override_text) => {
                let spans = vec![Span::Text(override_text.to_owned())];
                card_words(&spans, id, context)
            }
            None => card_words(&text.spans, id, context),
        })
        .into_any_element()
}

fn card_words(spans: &[Span], id: &str, context: &CardContext) -> AnyElement {
    let blocks = layout_card_blocks(spans);
    if has_links(&blocks) {
        context.count_control();
    }
    render_blocks(&blocks, id, false, context.cx)
}

fn facts_view(facts: &[CardFact], id: &str, context: &CardContext) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(FACT_GAP))
        .children(facts.iter().enumerate().map(|(index, fact)| {
            h_flex()
                .w_full()
                .items_start()
                .gap(px(COLUMN_GAP))
                .text_size(px(text_size(TextSize::Default)))
                .line_height(relative(TEXT_LINE_HEIGHT))
                .child(
                    div()
                        .w(px(FACT_TITLE_WIDTH))
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_muted())
                        .child(fact.title.clone()),
                )
                .child(div().flex_1().min_w(px(0.)).child(card_words(
                    &fact.value,
                    &format!("{id}-{index}"),
                    context,
                )))
        }))
        .into_any_element()
}

/// A column set with no column shown, or only empty ones, takes no room: no tint, padding or spacing.
fn has_shown_content(element: &CardElement, context: &CardContext) -> bool {
    match element {
        CardElement::Columns { columns, layout } => {
            let mut shown = columns
                .iter()
                .filter(|column| column_shown(column, context));
            shown.any(|column| layout.takes_room() || column.takes_room())
        }
        _ => true,
    }
}

fn column_shown(column: &CardColumn, context: &CardContext) -> bool {
    context.visible(column.id.as_ref(), column.visible)
        && column
            .target_width
            .is_none_or(|target| target.matches(context.width_class))
}

fn columns_view(
    columns: &[CardColumn],
    layout: &ContainerLayout,
    id: &str,
    context: &CardContext,
) -> AnyElement {
    let tint = container_tint(layout.style);
    div()
        .flex()
        .map(|row| {
            if layout.rtl && !mirrored() {
                row.flex_row_reverse()
            } else {
                row.flex_row()
            }
        })
        .items_stretch()
        .w_full()
        .when_some(layout.min_height, |row, height| row.min_h(px(height)))
        .when(tint.is_some() || layout.border, |row| {
            row.p(px(CONTAINER_PADDING))
                .rounded(px(container_radius(layout)))
        })
        .when_some(tint, |row, tint| row.bg(tint))
        .when(layout.border, |row| {
            row.border_1().border_color(container_border(layout.style))
        })
        .children(
            columns
                .iter()
                .enumerate()
                .filter(|(_, column)| column_shown(column, context))
                .enumerate()
                .flat_map(|(position, (index, column))| {
                    let gap = (position > 0).then(|| column_gap(column).into_any_element());
                    let column_id = format!("{id}-{index}");
                    let (items, layout) = (&column.items, &column.layout);
                    let select_action = column.select_action.as_ref();
                    let column = if items.is_empty() {
                        let sized = sized_column(div(), column.width);
                        empty_column(sized, layout, select_action, &column_id, context)
                    } else {
                        let content = selectable(
                            || {
                                container_view(items, &column_id, context, layout, None)
                                    .into_any_element()
                            },
                            select_action,
                            &column_id,
                            context,
                        );
                        let aligned =
                            v_flex()
                                .h_full()
                                .map(|aligned| match layout.vertical_alignment {
                                    VerticalAlignment::Top => aligned.justify_start(),
                                    VerticalAlignment::Center => aligned.justify_center(),
                                    VerticalAlignment::Bottom => aligned.justify_end(),
                                });
                        sized_column(aligned, column.width).child(content)
                    };
                    let column = column.debug_selector(|| column_id);
                    gap.into_iter().chain([column.into_any_element()])
                }),
        )
        .into_any_element()
}

/// The colour, border and picture of a column without items, as high as the row.
fn empty_column(
    column: Div,
    layout: &ContainerLayout,
    select_action: Option<&CardAction>,
    id: &str,
    context: &CardContext,
) -> Div {
    let radius = container_radius(layout);
    let tint = container_tint(layout.style);
    let padded = tint.is_some() || layout.border || layout.background_image.is_some();
    let area = || {
        div()
            .debug_selector(|| format!("{id}-area"))
            .size_full()
            .into_any_element()
    };
    column
        .relative()
        .when_some(layout.min_height, |column, height| column.min_h(px(height)))
        .when(padded, |column| {
            column.p(px(CONTAINER_PADDING)).rounded(px(radius))
        })
        .when_some(tint, |column, tint| column.bg(tint))
        .when(layout.border, |column| {
            column
                .border_1()
                .border_color(container_border(layout.style))
        })
        .when_some(layout.background_image.clone(), |column, url| {
            column.child(background_layer(&url, radius, context.cx))
        })
        .when(select_action.is_some(), |column| {
            column.child(div().absolute().inset_0().child(select_fitted(
                area,
                select_action,
                id,
                SelectFit::Area,
                context,
            )))
        })
}

/// The room between a column and the one before it, with a line in its middle for a separator.
fn column_gap(column: &CardColumn) -> Div {
    let spacing = spacing_pixels(column.spacing);
    let gap = div().flex_none();
    if !column.separator {
        return gap.w(px(spacing));
    }
    gap.px(px(spacing / 2.))
        .flex()
        .child(div().w(px(1.)).bg(theme::border()))
}

pub(super) fn sized_column(column: Div, width: ColumnWidth) -> Div {
    match width {
        ColumnWidth::Auto => column.flex_none(),
        ColumnWidth::Stretch => column.flex_1().min_w(px(0.)),
        ColumnWidth::Weighted(weight) => column
            .flex_basis(px(0.))
            .flex_grow(weight.max(0.))
            .min_w(px(0.)),
        ColumnWidth::Pixels(pixels) => column.w(px(pixels)).flex_none(),
    }
}

fn aligned_image(image: &CardImage, id: &str, context: &CardContext) -> AnyElement {
    h_flex()
        .w_full()
        .map(|row| match image.alignment {
            HorizontalAlignment::Left => row.justify_start(),
            HorizontalAlignment::Center => row.justify_center(),
            HorizontalAlignment::Right => row.justify_end(),
        })
        .child(selectable_image(image, id, context))
        .into_any_element()
}

fn selectable_image(image: &CardImage, id: &str, context: &CardContext) -> AnyElement {
    select_fitted(
        || image_view(image, id, context),
        image.select_action.as_ref(),
        id,
        SelectFit::Picture {
            has_menu: loaded_picture(image, context.cx).is_some(),
        },
        context,
    )
}

/// How a select action's wrapper is sized.
#[derive(Clone, Copy)]
enum SelectFit {
    /// The width of its parent.
    Fill,
    /// The whole of its parent, for a column without items.
    Area,
    /// Its content's size, for content of a fixed size such as an icon.
    Content,
    /// Its content's size, kept to the width of its column: a picture narrows with its column,
    /// and without the cap one asking for the full width card's width spills out of a narrower column.
    Picture { has_menu: bool },
}

fn select_fit<E: Styled>(wrapper: E, fit: SelectFit) -> E {
    match fit {
        SelectFit::Fill => wrapper.w_full(),
        SelectFit::Area => wrapper.size_full(),
        SelectFit::Content => wrapper.self_start().flex_none(),
        SelectFit::Picture { .. } => wrapper.self_start().flex_none().max_w(relative(1.)),
    }
}

/// An area as wide as its parent. What `build` draws in it names it for a screen reader.
pub(super) fn selectable(
    build: impl FnOnce() -> AnyElement,
    select_action: Option<&CardAction>,
    id: &str,
    context: &CardContext,
) -> AnyElement {
    select_fitted(build, select_action, id, SelectFit::Fill, context)
}

trait ClickableArea: SpokenControl {
    /// Named after what stands in it. macOS leaves out what is inside a button, so an area with
    /// controls of its own is a group that can be pressed.
    fn area_named(self, action: &CardAction, told: &Told) -> Self {
        let name = truncated(&action_name(action, &told.words), AREA_NAME_LIMIT);
        match told.has_controls {
            true => self.role(Role::Group).aria_label(name),
            false => self.button_named(name),
        }
    }
}

impl<E: SpokenControl> ClickableArea for E {}

/// Never empty: a card can leave out the title and show only a picture.
pub(super) fn action_name(action: &CardAction, words: &str) -> String {
    let tooltip = action.tooltip.as_deref().unwrap_or_default();
    let title = Some(action.title.trim()).filter(|title| !title.is_empty());
    let title = title.unwrap_or(tooltip);
    if !stands_in(words, title) {
        return joined([title.to_owned(), words.to_owned()]);
    }
    match &action.kind {
        _ if !words.is_empty() => words.to_owned(),
        CardActionKind::OpenUrl(_) => tr("common.open_link"),
        CardActionKind::Submit(_) | CardActionKind::Execute(_) => tr("common.send"),
        _ => tr("common.open"),
    }
}

/// Whether `words` hold the whole title, not only as a part of a longer word.
fn stands_in(words: &str, title: &str) -> bool {
    let goes_on = |next: Option<char>| next.is_some_and(char::is_alphanumeric);
    title.is_empty()
        || words.match_indices(title).any(|(start, found)| {
            let after = &words[start + found.len()..];
            !goes_on(words[..start].chars().next_back()) && !goes_on(after.chars().next())
        })
}

fn select_fitted(
    build: impl FnOnce() -> AnyElement,
    select_action: Option<&CardAction>,
    id: &str,
    fit: SelectFit,
    context: &CardContext,
) -> AnyElement {
    let select_key = format!("{id}-select");
    let clickable = select_action.filter(|action| action.is_clickable());
    let Some((action, handler)) = clickable
        .and_then(|action| Some((action, click_handler(action, &select_key, None, context)?)))
    else {
        return build();
    };
    let (content, told) = context.told_by(build);
    context.count_control();
    let group = SharedString::from(select_key.clone());
    div()
        .id(ElementId::Name(select_key.into()))
        .group(group.clone())
        .relative()
        .cursor_pointer()
        .map(|wrapper| select_fit(wrapper, fit))
        .when(
            matches!(fit, SelectFit::Picture { has_menu: true }),
            |wrapper| wrapper.menu_key_as_right_click(),
        )
        .area_named(action, &told)
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            handler(cx)
        })
        .child(content)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(CONTAINER_RADIUS))
                .group_hover(group, |tint| tint.bg(white().opacity(SELECT_TINT))),
        )
        .into_any_element()
}

/// The pixels of a card picture, once they are there. Its menu needs them.
fn loaded_picture(image: &CardImage, cx: &App) -> Option<Arc<RenderImage>> {
    let state = cx.global::<AppHandle>().0.read(cx);
    let entry = state.directory.image(&image.url)?;
    cached_image(&ImageSource::from(entry.path.clone()), cx)
}

fn image_view(image: &CardImage, id: &str, context: &CardContext) -> AnyElement {
    context.tell(|lines| lines.extend(image.alt_text.clone()));
    let named = named_image_width(image.size, context.content_width);
    let width = match (image.width, image.height, named) {
        (Some(width), _, _) => width,
        (None, Some(height), _) => height,
        (None, None, Some(width)) => width,
        (None, None, None) => MEDIUM_IMAGE,
    }
    .min(CARD_FULL_WIDTH - 2. * CARD_PADDING);
    let height = fixed_image_height(image.height, image.person, width);
    // A person picture without a height of its own stays square at the width its column leaves.
    let square = image.person && image.height.is_none();
    let radius = px(if image.person {
        width.min(height.unwrap_or(width)) / 2.
    } else {
        IMAGE_RADIUS
    });
    let pending = |width: f32| {
        image_frame(
            width,
            Some(height.unwrap_or(IMAGE_PENDING_HEIGHT)),
            false,
            square,
        )
        .id(ElementId::Name(id.to_owned().into()))
        .rounded(radius)
        .child(image_placeholder(radius))
        .into_any_element()
    };
    if !EXTERNAL_IMAGE_SCHEMES
        .iter()
        .any(|scheme| image.url.starts_with(scheme))
    {
        return pending(width);
    }
    // Remote images are fetched by the engine through Teams, never by GPUI.
    let state = context.cx.global::<AppHandle>().0.read(context.cx);
    let cached = state.directory.image(&image.url).cloned();
    let (source, natural, height) = match cached {
        Some(entry) => (ImageSource::from(entry.path), entry.size, height),
        None => {
            if state.directory.image_failed(&image.url) || !state.loads_public_images() {
                // A picture that can be clicked is better named after what a click does.
                if image.select_action.is_none() {
                    context.tell(|lines| lines.push(tr("card.image_unavailable")));
                }
                return image_frame(
                    width,
                    Some(height.unwrap_or(IMAGE_PENDING_HEIGHT)),
                    false,
                    square,
                )
                .child(
                    div()
                        .text_color(theme::text_muted())
                        .child(tr("card.image_unavailable")),
                )
                .into_any_element();
            }
            return pending(width);
        }
    };
    let fit = PictureFit::new(width, height, natural);
    let alt_text = image.alt_text.clone();
    let pixels = loaded_picture(image, context.cx);
    let picture = img(bounded(source))
        .rounded(radius)
        .with_loading(move || image_placeholder(radius))
        .with_fallback(move || image_placeholder(radius));
    let frame = image_frame(fit.width(), height, fit.unknown_size(), square)
        .id(ElementId::Name(id.to_owned().into()))
        .debug_selector(|| id.to_owned())
        .rounded(radius)
        .when_some(image.background_color, |frame, color| frame.bg(rgba(color)))
        .when_some(alt_text, |frame, alt_text| {
            frame.tooltip(move |window, cx| Tooltip::new(alt_text.clone()).build(window, cx))
        })
        .child(fit.apply(picture));
    match pixels {
        Some(pixels) => {
            with_card_image_menu(frame, pixels, context.share.clone()).into_any_element()
        }
        None => frame.into_any_element(),
    }
}

/// How a card picture fills its box.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PictureFit {
    /// The card fixes the height: the picture covers the box.
    Fixed(f32),
    /// Own aspect ratio (width / height) at this width, already narrowed so the height stays within
    /// [`IMAGE_MAX_AUTO_HEIGHT`]. The box holds that height before the file is decoded.
    Known { width: f32, ratio: f32 },
    /// Own aspect ratio, size known only once loaded: the height cap scales the picture down inside its box.
    /// Two limits of the layout engine remain: a capped tall picture is centred in a box of the full width,
    /// and in a column narrower than the width the box keeps the height of the full width (a few pixels for a bar).
    Unknown(f32),
}

impl PictureFit {
    fn new(width: f32, height: Option<f32>, natural: Option<(u32, u32)>) -> PictureFit {
        if height.is_some() {
            return PictureFit::Fixed(width);
        }
        match natural
            .filter(|(natural_width, natural_height)| *natural_width > 0 && *natural_height > 0)
        {
            Some((natural_width, natural_height)) => {
                let ratio = natural_width as f32 / natural_height as f32;
                PictureFit::Known {
                    width: width.min(IMAGE_MAX_AUTO_HEIGHT * ratio),
                    ratio,
                }
            }
            None => PictureFit::Unknown(width),
        }
    }

    fn width(self) -> f32 {
        match self {
            PictureFit::Fixed(width)
            | PictureFit::Known { width, .. }
            | PictureFit::Unknown(width) => width,
        }
    }

    fn unknown_size(self) -> bool {
        matches!(self, PictureFit::Unknown(_))
    }

    /// Without a fixed height the picture takes its width, narrowed to the column, and its own aspect ratio.
    /// A cap on the picture's height would stop the height from following a narrowed width, so a known size
    /// caps through the width and only a picture of unknown size carries the height cap itself.
    fn apply(self, picture: Img) -> Img {
        match self {
            PictureFit::Fixed(_) => picture.size_full().object_fit(ObjectFit::Cover),
            PictureFit::Known { width, ratio } => picture
                .w(px(width))
                .max_w(relative(1.))
                .aspect_ratio(ratio)
                .object_fit(ObjectFit::Contain),
            PictureFit::Unknown(width) => picture
                .w(px(width))
                .max_w(relative(1.))
                .max_h(px(IMAGE_MAX_AUTO_HEIGHT))
                .object_fit(ObjectFit::Contain),
        }
    }
}

/// The box around a card image. A picture of unknown size sits in a flex box so its height cap holds.
/// A `square` box takes its height from its width after a narrow column caps it, not from `height`.
fn image_frame(width: f32, height: Option<f32>, unknown_size: bool, square: bool) -> Div {
    div()
        .w(px(width))
        .max_w(relative(1.))
        .when(square, |frame| frame.aspect_square())
        .when(!square, |frame| {
            frame.when_some(height, |frame, height| frame.h(px(height)))
        })
        .when(unknown_size, |frame| frame.flex().items_start())
        .flex_none()
        .overflow_hidden()
}

/// The height the card fixes: its own, or the width for a person picture so it stays a circle.
/// `None` lets the picture keep its own aspect ratio, never a square: a wide percentage bar stays a thin bar.
fn fixed_image_height(declared: Option<f32>, person: bool, width: f32) -> Option<f32> {
    declared.or(person.then_some(width))
}

fn image_placeholder(radius: Pixels) -> AnyElement {
    div()
        .w_full()
        .h_full()
        .min_h(px(IMAGE_PENDING_HEIGHT))
        .rounded(radius)
        .bg(theme::surface_raised())
        .into_any_element()
}

fn named_image_width(size: ImageSize, content_width: f32) -> Option<f32> {
    match size {
        ImageSize::Small => Some(SMALL_IMAGE),
        ImageSize::Medium => Some(MEDIUM_IMAGE),
        ImageSize::Large => Some(LARGE_IMAGE),
        ImageSize::Stretch => Some(content_width),
        ImageSize::Auto => None,
    }
}

fn actions_view(actions: &[CardAction], id: &str, context: &CardContext) -> Div {
    let open_card = context
        .state
        .open_card(id)
        .and_then(|index| actions.get(index))
        .and_then(|action| match &action.kind {
            CardActionKind::ShowCard(card) => Some((action, card.as_ref())),
            _ => None,
        });
    let split = split_overflow(actions, |action| {
        context.visible(action.id.as_ref(), action.visible)
    });
    let overflow_key = format!("{id}-overflow");
    let overflow_open = !split.overflow.is_empty() && context.state.slot(&overflow_key, 0) == 1;
    v_flex()
        .w_full()
        .gap(px(ACTION_GAP))
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(ACTION_GAP))
                .children(
                    split
                        .primary
                        .iter()
                        .map(|&index| action_or_popover(&actions[index], index, id, context)),
                )
                .when(!split.overflow.is_empty(), |row| {
                    row.child(overflow_button(&overflow_key, overflow_open, context))
                }),
        )
        .when(overflow_open, |column| {
            column.child(
                v_flex()
                    .self_start()
                    .items_start()
                    .gap(px(OVERFLOW_PANEL_PADDING))
                    .p(px(OVERFLOW_PANEL_PADDING))
                    .rounded(px(CONTAINER_RADIUS))
                    .bg(theme::surface_raised())
                    .children(
                        split
                            .overflow
                            .iter()
                            .map(|&index| action_or_popover(&actions[index], index, id, context)),
                    ),
            )
        })
        .when_some(open_card, |column, (action, card)| {
            let nested_id = format!("{id}-show");
            let nested_context = context.nested(card, action);
            column.child(
                v_flex()
                    .w_full()
                    .p(px(CONTAINER_PADDING))
                    .gap(px(ACTION_GAP))
                    .rounded(px(CONTAINER_RADIUS))
                    .bg(theme::surface_raised())
                    .child(items_view(&card.items, &nested_id, &nested_context, false))
                    .when(!card.actions.is_empty(), |nested| {
                        nested.child(actions_view(
                            &card.actions,
                            &format!("{nested_id}-actions"),
                            &nested_context,
                        ))
                    }),
            )
        })
}

fn overflow_button(overflow_key: &str, open: bool, context: &CardContext) -> Stateful<Div> {
    let [close, reveal] = [0, 1].map(|value| slot_handler(context, overflow_key, value));
    let key = overflow_key.to_owned();
    let is_open = Rc::new(move |cx: &App| card_state(cx).slot(&key, 0) == 1);
    let was_open = is_open.clone();
    action_frame(overflow_key, theme::border_strong())
        .text_color(theme::accent_text())
        .cursor_pointer()
        .hover(|button| button.bg(theme::row_hover()))
        .when(open, |button| button.bg(theme::row_hover()))
        .popup_trigger_tooltip_text(open, tr("card.more_actions"))
        .child(ACTION_OVERFLOW_LABEL)
        .button_named(joined([tr("card.more_actions"), open_words(open)]))
        .on_fold(
            open,
            move |cx| is_open(cx),
            move |_, _, cx| {
                cx.stop_propagation();
                if was_open(cx) { close(cx) } else { reveal(cx) }
            },
        )
}

/// As it is when a press arrives, which can be later than the last frame.
fn card_state(cx: &App) -> &CardState {
    &cx.global::<AppHandle>().0.read(cx).cards
}

fn action_frame(button_id: &str, border: Hsla) -> Stateful<Div> {
    div()
        .id(ElementId::Name(button_id.to_owned().into()))
        .px(px(12.))
        .py(px(6.))
        .rounded(px(ACTION_RADIUS))
        .border_1()
        .border_color(border)
        .text_size(px(ACTION_TEXT_SIZE))
        .font_weight(FontWeight::SEMIBOLD)
}

pub(super) fn slot_handler(context: &CardContext, slot_key: &str, value: usize) -> ClickHandler {
    let scope = context.scope.clone();
    let slot_key = slot_key.to_owned();
    Rc::new(move |cx| {
        let (scope, slot_key) = (scope.clone(), slot_key.clone());
        cx.global::<AppHandle>().0.clone().update(cx, |state, cx| {
            state.set_card_slot(&scope, &slot_key, value, cx)
        });
    })
}

fn action_or_popover(
    action: &CardAction,
    index: usize,
    actions_id: &str,
    context: &CardContext,
) -> AnyElement {
    let button = action_button(action, index, actions_id, context);
    let enabled = context.action_enabled(action.id.as_ref(), action.enabled);
    match &action.kind {
        CardActionKind::Popover { card, max_width } if enabled => popover_button(
            &format!("{actions_id}-{index}"),
            CardButton {
                button,
                name: spoken_name(action, context),
            },
            card,
            *max_width,
            context,
        ),
        _ => button.into_any_element(),
    }
}

fn action_button(
    action: &CardAction,
    index: usize,
    actions_id: &str,
    context: &CardContext,
) -> Stateful<Div> {
    let button_id = format!("{actions_id}-{index}");
    let phase = context.state.phase(&button_id).cloned();
    let open = context.state.open_card(actions_id) == Some(index);
    let title = context.action_title(action.id.as_ref(), &action.title);
    let label = action_label(action, title, &phase, open, context.cx);
    let source = context.source_name.clone();
    let name = action_name(action, "");
    let state = Some(action_state(action, &phase, open)).filter(|state| *state != name);
    let spoken = joined([spoken_name(action, context), state.unwrap_or_default()]);
    let label = h_flex()
        .gap(px(ACTION_ICON_GAP))
        .child(label)
        .when_some(source, |row, source| row.child(format!("({source})")));
    let border = match phase {
        Some(ActionPhase::Failed(_)) => theme::red(),
        _ => theme::border_strong(),
    };
    let button = action_frame(&button_id, border)
        .child(label)
        .button_named(spoken);
    let is_enabled = context.action_enabled(action.id.as_ref(), action.enabled);
    if !is_enabled || !action.is_clickable() {
        let hint = refusal(action);
        return button
            .text_color(theme::text_muted())
            .opacity(ACTION_DISABLED_OPACITY)
            .when_some(hint, |button, hint| {
                button.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            })
            .on_press_nothing();
    }
    let enabled = button.text_color(theme::accent_text());
    if phase == Some(ActionPhase::Busy) {
        return enabled.opacity(ACTION_BUSY_OPACITY).on_press_nothing();
    }
    let hint = failure_reason(&phase)
        .or_else(|| context.action_tooltip(action.id.as_ref(), action.tooltip.as_deref()));
    let enabled = enabled
        .cursor_pointer()
        .hover(|button| button.bg(theme::row_hover()))
        .when_some(hint, |button, hint| {
            button.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
        });
    let Some(handler) = click_handler(action, &button_id, Some((actions_id, index)), context)
    else {
        return enabled;
    };
    let press = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        handler(cx)
    };
    if !matches!(action.kind, CardActionKind::ShowCard(_)) {
        return enabled.on_press(press);
    }
    let actions_id = actions_id.to_owned();
    let is_open = move |cx: &App| card_state(cx).open_card(&actions_id) == Some(index);
    enabled.on_fold(open, is_open, press)
}

fn spoken_name(action: &CardAction, context: &CardContext) -> String {
    let source = context.source_name.clone();
    joined([action_name(action, ""), source.unwrap_or_default()])
}

fn click_handler(
    action: &CardAction,
    action_key: &str,
    show_card: Option<(&str, usize)>,
    context: &CardContext,
) -> Option<ClickHandler> {
    let scope = context.scope.clone();
    match &action.kind {
        CardActionKind::OpenUrl(url) => {
            let url = url.clone();
            Some(Rc::new(move |cx| crate::render::hooks::open_link(&url, cx)))
        }
        CardActionKind::Submit(_) | CardActionKind::Execute(_) => {
            let action = action.clone();
            let action_key = action_key.to_owned();
            let inputs = context.inputs.clone();
            Some(Rc::new(move |cx| {
                let (scope, action, action_key, inputs) = (
                    scope.clone(),
                    action.clone(),
                    action_key.clone(),
                    inputs.clone(),
                );
                cx.global::<AppHandle>().0.clone().update(cx, |state, cx| {
                    state.run_card_action(scope, action_key, action, inputs, cx)
                });
            }))
        }
        CardActionKind::ShowCard(_) => {
            let (actions_id, index) = show_card?;
            let actions_id = actions_id.to_owned();
            Some(Rc::new(move |cx| {
                let (scope, actions_id) = (scope.clone(), actions_id.clone());
                cx.global::<AppHandle>().0.clone().update(cx, |state, cx| {
                    state.toggle_show_card(&scope, &actions_id, index, cx)
                });
            }))
        }
        CardActionKind::ToggleVisibility(targets) => {
            let elements: Vec<(String, bool, Option<bool>)> = targets
                .iter()
                .map(|target| {
                    let initial = context
                        .initial_visibility
                        .get(&target.element_id)
                        .copied()
                        .unwrap_or(true);
                    (target.element_id.clone(), initial, target.visible)
                })
                .collect();
            let root_key = context.root_key.clone();
            Some(Rc::new(move |cx| {
                let (scope, root_key, elements) =
                    (scope.clone(), root_key.clone(), elements.clone());
                cx.global::<AppHandle>().0.clone().update(cx, |state, cx| {
                    state.toggle_card_elements(&scope, &root_key, elements, cx)
                });
            }))
        }
        CardActionKind::ResetInputs(input_ids) => {
            let input_ids = input_ids.clone();
            Some(Rc::new(move |cx| {
                let (scope, input_ids) = (scope.clone(), input_ids.clone());
                cx.global::<AppHandle>().0.clone().update(cx, |state, cx| {
                    state.reset_card_inputs(&scope, &input_ids, cx)
                });
            }))
        }
        CardActionKind::RunCommands(run) => {
            let (scope, action_key, card_path, run) = (
                scope.clone(),
                action_key.to_string(),
                context.card_path.clone(),
                run.clone(),
            );
            Some(Rc::new(move |cx| {
                let (scope, action_key, card_path, run) = (
                    scope.clone(),
                    action_key.clone(),
                    card_path.clone(),
                    run.clone(),
                );
                cx.global::<AppHandle>().0.clone().update(cx, |state, cx| {
                    state.run_card_commands(&scope, &action_key, &card_path, &run, cx)
                });
            }))
        }
        CardActionKind::Popover { .. }
        | CardActionKind::Unavailable(_)
        | CardActionKind::Unsupported => None,
    }
}

/// Why an action that can't be clicked does nothing here.
fn refusal(action: &CardAction) -> Option<String> {
    match action.kind {
        _ if action.is_clickable() => None,
        _ if !action.enabled => action.tooltip.clone(),
        CardActionKind::Unavailable(reason) => Some(unavailable_reason(reason)),
        _ => Some(tr("card.not_supported")),
    }
}

/// What the look of the button tells about it.
pub(super) fn action_state(action: &CardAction, phase: &Option<ActionPhase>, open: bool) -> String {
    match phase {
        Some(ActionPhase::Busy) => tr("common.sending"),
        Some(ActionPhase::Done) => tr("common.done"),
        Some(ActionPhase::Failed(reason)) => reason.clone(),
        None if !action.is_clickable() => refusal(action).unwrap_or_default(),
        None if matches!(action.kind, CardActionKind::ShowCard(_)) => open_words(open),
        None => String::new(),
    }
}

fn failure_reason(phase: &Option<ActionPhase>) -> Option<String> {
    match phase {
        Some(ActionPhase::Failed(reason)) => Some(reason.clone()),
        _ => None,
    }
}

fn action_label(
    action: &CardAction,
    title: &str,
    phase: &Option<ActionPhase>,
    open: bool,
    cx: &App,
) -> AnyElement {
    match phase {
        Some(ActionPhase::Busy) => format!("{title}...").into_any_element(),
        Some(ActionPhase::Done) => h_flex()
            .gap(px(ACTION_ICON_GAP))
            .items_center()
            .child(symbol("done", ACTION_CHECK_SIZE, theme::green()))
            .child(title.to_owned())
            .into_any_element(),
        _ if open => titled(action, format!("{title} ^"), cx),
        _ => titled(action, title.to_owned(), cx),
    }
}

fn titled(action: &CardAction, text: String, cx: &App) -> AnyElement {
    let text = text.trim().to_owned();
    match action.icon.as_ref().map(|icon| action_icon_view(icon, cx)) {
        Some(icon) => h_flex()
            .gap(px(ACTION_ICON_GAP))
            .items_center()
            .child(icon)
            .when(!text.is_empty(), |row| row.child(text))
            .into_any_element(),
        None => text.into_any_element(),
    }
}

/// The core crate keeps English reasons; the known ones are translated here.
fn unavailable_reason(reason: &str) -> String {
    match reason {
        "Adding apps is not supported" => tr("card.add_app_unavailable"),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod image_size_tests {
    use teams_core::{AdaptiveCard, ImageSize};

    use super::{
        CARD_FULL_WIDTH, CARD_PADDING, content_width, fixed_image_height, named_image_width,
    };

    #[test]
    fn a_stretched_picture_fills_a_full_width_card() {
        let card = |settings: &str| {
            let card = format!(
                r#"{{"type": "AdaptiveCard", {settings} "body": [{{"type": "Image", "url": "https://example.com/a.png", "size": "Stretch"}}]}}"#
            );
            AdaptiveCard::parse(&card).unwrap()
        };
        let full = content_width(&card(r#""msteams": {"width": "Full"},"#));
        assert_eq!(full, CARD_FULL_WIDTH - 2. * CARD_PADDING);
        assert_eq!(named_image_width(ImageSize::Stretch, full), Some(full));
        let standard = content_width(&card(""));
        assert!(standard < full);
        assert_eq!(
            named_image_width(ImageSize::Stretch, standard),
            Some(standard)
        );
    }

    #[test]
    fn a_declared_height_wins() {
        assert_eq!(fixed_image_height(Some(8.), false, 456.), Some(8.));
        assert_eq!(fixed_image_height(Some(32.), true, 40.), Some(32.));
    }

    #[test]
    fn a_person_picture_without_a_height_stays_square() {
        assert_eq!(fixed_image_height(None, true, 40.), Some(40.));
    }

    #[test]
    fn other_pictures_keep_their_own_aspect_ratio() {
        assert_eq!(fixed_image_height(None, false, 456.), None);
    }
}

#[cfg(test)]
mod picture_layout_tests {
    use std::sync::Arc;

    use gpui_kit::{
        Context, ImageSource, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        RenderImage, Size, Styled as _, TestAppContext, VisualTestContext, Window, div, img, px,
    };

    use super::{IMAGE_MAX_AUTO_HEIGHT, PictureFit, SelectFit, image_frame, select_fit};

    const PICTURE: &str = "card-picture";
    const FRAME: &str = "card-picture-frame";

    struct Column {
        width: f32,
        picture: (u32, u32),
        known: bool,
        loaded: bool,
    }

    impl Render for Column {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (width, height) = self.picture;
            let frame = image::Frame::new(image::RgbaImage::new(width, height));
            let source: ImageSource = if self.loaded {
                Arc::new(RenderImage::new(vec![frame])).into()
            } else {
                // A file that is still being decoded.
                ImageSource::Custom(Arc::new(|_, _| None))
            };
            let picture = img(source).debug_selector(|| PICTURE.into());
            let fit = PictureFit::new(456., None, self.known.then_some(self.picture));
            div().w(px(self.width)).flex().flex_col().child(
                div().w_full().flex().flex_row().child(
                    image_frame(fit.width(), None, fit.unknown_size(), false)
                        .debug_selector(|| FRAME.into())
                        .child(fit.apply(picture)),
                ),
            )
        }
    }

    struct Laid {
        picture: Size<gpui_kit::Pixels>,
        frame: Size<gpui_kit::Pixels>,
    }

    fn laid_out(cx: &mut TestAppContext, width: f32, picture: (u32, u32), known: bool) -> Laid {
        laid_out_when(cx, width, picture, known, true)
    }

    fn laid_out_when(
        cx: &mut TestAppContext,
        width: f32,
        picture: (u32, u32),
        known: bool,
        loaded: bool,
    ) -> Laid {
        let window = cx.add_window(|_, _| Column {
            width,
            picture,
            known,
            loaded,
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        Laid {
            picture: visual.debug_bounds(PICTURE).expect("picture").size,
            frame: visual.debug_bounds(FRAME).expect("frame").size,
        }
    }

    fn pixels(size: Size<gpui_kit::Pixels>) -> (f32, f32) {
        (f32::from(size.width), f32::from(size.height))
    }

    /// A stretched person picture in a full width card asks for the card's content width.
    struct PersonColumn {
        width: f32,
    }

    impl Render for PersonColumn {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let frame = image::Frame::new(image::RgbaImage::new(64, 64));
            let source: ImageSource = Arc::new(RenderImage::new(vec![frame])).into();
            let picture = img(source).debug_selector(|| PICTURE.into());
            let fit = PictureFit::new(696., Some(696.), Some((64, 64)));
            div().w(px(self.width)).flex().flex_col().child(
                div().w_full().flex().flex_row().child(
                    image_frame(fit.width(), Some(696.), fit.unknown_size(), true)
                        .debug_selector(|| FRAME.into())
                        .child(fit.apply(picture)),
                ),
            )
        }
    }

    #[gpui_kit::test]
    fn a_stretched_person_picture_stays_square_in_a_narrow_column(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| PersonColumn { width: 456. });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        let frame = visual.debug_bounds(FRAME).expect("frame").size;
        let picture = visual.debug_bounds(PICTURE).expect("picture").size;
        assert_eq!(pixels(frame), (456., 456.));
        assert_eq!(pixels(picture), (456., 456.));
    }

    /// A stretched picture with a select action, in its fitting wrapper, in a column narrower
    /// than the full width card.
    struct SelectableColumn {
        width: f32,
    }

    impl Render for SelectableColumn {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let frame = image::Frame::new(image::RgbaImage::new(1392, 32));
            let source: ImageSource = Arc::new(RenderImage::new(vec![frame])).into();
            let picture = img(source).debug_selector(|| PICTURE.into());
            let fit = PictureFit::new(696., None, Some((1392, 32)));
            div().w(px(self.width)).flex().flex_col().child(
                select_fit(div(), SelectFit::Picture { has_menu: false }).child(
                    image_frame(fit.width(), None, fit.unknown_size(), false)
                        .debug_selector(|| FRAME.into())
                        .child(fit.apply(picture)),
                ),
            )
        }
    }

    /// A selectable icon of 72 px in a column of 40 px.
    struct SelectableIcon;

    impl Render for SelectableIcon {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(40.)).flex().flex_col().child(
                select_fit(div(), SelectFit::Content)
                    .debug_selector(|| FRAME.into())
                    .child(div().size(px(72.)).flex_none()),
            )
        }
    }

    #[gpui_kit::test]
    fn a_selectable_icon_keeps_its_size_for_the_hover_tint(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| SelectableIcon);
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        let wrapper = visual.debug_bounds(FRAME).expect("wrapper").size;
        assert_eq!(pixels(wrapper), (72., 72.));
    }

    #[gpui_kit::test]
    fn a_selectable_stretched_picture_keeps_to_its_column(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| SelectableColumn { width: 456. });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        let frame = visual.debug_bounds(FRAME).expect("frame").size;
        let (width, height) = pixels(frame);
        assert_eq!(width, 456.);
        // Layout rounds the height to the half pixel.
        assert!((height - 456. / 1392. * 32.).abs() < 0.5, "height {height}");
    }

    #[gpui_kit::test]
    fn a_bar_keeps_its_aspect_ratio_in_a_wide_card(cx: &mut TestAppContext) {
        for known in [true, false] {
            let laid = laid_out(cx, 600., (912, 16), known);
            assert_eq!(pixels(laid.picture), (456., 8.), "known {known}");
            assert_eq!(pixels(laid.frame), (456., 8.), "known {known}");
        }
    }

    #[gpui_kit::test]
    fn a_known_bar_narrows_with_its_column_instead_of_being_cropped(cx: &mut TestAppContext) {
        let laid = laid_out(cx, 200., (912, 16), true);
        let (width, height) = pixels(laid.picture);
        assert_eq!(width, 200.);
        // Layout rounds to device pixels.
        assert!((height - 200. * 16. / 912.).abs() <= 0.5, "{height}");
        assert_eq!(pixels(laid.frame), pixels(laid.picture));
    }

    #[gpui_kit::test]
    fn a_tall_known_picture_is_scaled_down_whole(cx: &mut TestAppContext) {
        let laid = laid_out(cx, 600., (300, 800), true);
        assert_eq!(pixels(laid.picture), (270., IMAGE_MAX_AUTO_HEIGHT));
        assert_eq!(pixels(laid.frame), pixels(laid.picture));
    }

    #[gpui_kit::test]
    fn a_tall_picture_of_unknown_size_is_capped_on_the_picture(cx: &mut TestAppContext) {
        let laid = laid_out(cx, 600., (300, 800), false);
        // The picture box itself is capped, so the contained picture is scaled, not cut off by the frame.
        assert_eq!(pixels(laid.picture), (456., IMAGE_MAX_AUTO_HEIGHT));
        assert_eq!(pixels(laid.frame), pixels(laid.picture));
    }

    #[gpui_kit::test]
    fn a_known_picture_holds_its_height_before_it_is_decoded(cx: &mut TestAppContext) {
        let laid = laid_out_when(cx, 600., (912, 16), true, false);
        assert_eq!(pixels(laid.frame), (456., 8.));
    }

    #[gpui_kit::test]
    fn a_bar_of_unknown_size_in_a_narrow_column_stays_thin(cx: &mut TestAppContext) {
        let laid = laid_out(cx, 200., (912, 16), false);
        let (width, height) = pixels(laid.picture);
        assert_eq!(width, 200.);
        // The box keeps at most the bar's height at the full width; the picture is contained in it.
        assert!(height <= 456. * 16. / 912., "{height}");
        assert_eq!(pixels(laid.frame), pixels(laid.picture));
    }
}

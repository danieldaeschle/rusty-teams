//! The source behind a number in the answer of a bot: its title, what it says, and its link.
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{Citation, citation_of_link};

use crate::app_state::AppHandle;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use app_ui_kit::render::hooks::{is_openable_link, open_link};
use app_ui_kit::spoken::SpokenControl as _;

const CARD_WIDTH: f32 = 300.;
const CARD_PADDING: f32 = 14.;
const CARD_RADIUS: f32 = 12.;
const CARD_MARGIN: f32 = 8.;
const CLICK_OFFSET: f32 = 4.;
const EXCERPT_LINES: usize = 8;

pub const CITATION_CARD_TAG: &str = "citation-card";

pub struct CitationClosed;

pub struct CitationCard {
    citation: Citation,
    anchor: Point<Pixels>,
    focus_handle: FocusHandle,
}

impl EventEmitter<CitationClosed> for CitationCard {}

/// `true` when the link was the number of a source and has been handled.
pub fn open_citation_link(url: &str, position: Point<Pixels>, cx: &mut App) -> bool {
    if citation_of_link(url).is_none() {
        return false;
    }
    if let Some(handle) = cx.try_global::<AppHandle>() {
        let app = handle.0.clone();
        app.update(cx, |state, cx| state.open_citation(url, position, cx));
    }
    true
}

impl CitationCard {
    pub fn new(
        citation: Citation,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        CitationCard {
            citation,
            anchor,
            focus_handle,
        }
    }
}

impl Render for CitationCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let citation = &self.citation;
        let title = format!("{}. {}", citation.number, citation.title);
        let link = citation.link.clone().filter(|link| is_openable_link(link));
        let close = |_: &mut Self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>| {
            cx.emit(CitationClosed)
        };
        let card = v_flex()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(CitationClosed);
                }
            }))
            .id(CITATION_CARD_TAG)
            .debug_selector(|| CITATION_CARD_TAG.into())
            .role(Role::Dialog)
            .aria_label(title.clone())
            .aria_description(citation.excerpt.clone().unwrap_or_default())
            .w(px(CARD_WIDTH))
            .p(px(CARD_PADDING))
            .gap(px(8.))
            .rounded(px(CARD_RADIUS))
            .flyout_surface()
            .text_color(theme::text())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .children(citation.excerpt.clone().map(|excerpt| {
                div()
                    .text_size(theme::text_label())
                    .text_color(theme::text_soft())
                    .line_clamp(EXCERPT_LINES)
                    .child(excerpt)
            }))
            .when_some(link, |card, link| {
                card.child(
                    div()
                        .id("citation-open")
                        .cursor_pointer()
                        .text_size(theme::text_label())
                        .text_color(theme::accent_text())
                        .hover(|button| button.underline())
                        .child(tr("message_row.citation_open"))
                        .button_named(tr("message_row.citation_open"))
                        .on_press(cx.listener(move |_, _, _, cx| {
                            open_link(&link, cx);
                            cx.emit(CitationClosed);
                        })),
                )
            });
        div()
            .id("citation-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(close))
            .on_mouse_down(MouseButton::Right, cx.listener(close))
            .child(
                deferred(
                    anchored()
                        .position(self.anchor + point(px(CLICK_OFFSET), px(CLICK_OFFSET)))
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(CARD_MARGIN))
                        .child(card),
                )
                .with_priority(2),
            )
            .into_any_element()
    }
}

use std::rc::Rc;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use app_base::theme;
use app_base::ui_locale::tr;

const PILL_HEIGHT: f32 = 26.;
const PILL_PADDING: f32 = 10.;
const PILL_GAP: f32 = 8.;
const PILL_TEXT_SIZE: f32 = 12.;
const EDIT_TEXT_SIZE: f32 = 13.;
const EDIT_RADIUS: f32 = 12.;
pub const REACTION_PILL: &str = "shell/islands/main/reaction-pill";

pub type PillAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// An agent's pending reaction or change to one message, with Accept and Discard.
#[derive(Clone)]
pub struct ReactionPill {
    pub agent: &'static str,
    /// The emoji, or what happens ("remove 👍", "delete this message").
    pub label: String,
    /// The proposed text of an edit, shown in full under the label.
    pub new_text: Option<String>,
    pub accept: PillAction,
    pub discard: PillAction,
}

fn pill_link(id: String, label: String, color: Hsla, action: PillAction) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex_none()
        .cursor_pointer()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .hover(|link| link.underline())
        .child(label)
        .on_click(move |_, window, cx| action(window, cx))
}

fn pill_links(pill: &ReactionPill, key: &str) -> [Stateful<Div>; 2] {
    [
        pill_link(
            format!("reaction-accept-{key}"),
            tr("notify.accept"),
            theme::accent_text(),
            pill.accept.clone(),
        ),
        pill_link(
            format!("reaction-discard-{key}"),
            tr("proposal.discard"),
            theme::text_muted(),
            pill.discard.clone(),
        ),
    ]
}

pub fn reaction_pill(pill: ReactionPill, key: &str) -> Div {
    if let Some(text) = pill.new_text.clone() {
        return edit_note(pill, text, key);
    }
    h_flex()
        .h(px(PILL_HEIGHT))
        .flex_none()
        .items_center()
        .gap(px(PILL_GAP))
        .px(px(PILL_PADDING))
        .rounded_full()
        .bg(theme::row_hover())
        .text_size(px(PILL_TEXT_SIZE))
        .debug_selector(|| REACTION_PILL.into())
        .child(
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(format!("{}: {}", pill.agent, pill.label)),
        )
        .children(pill_links(&pill, key))
}

fn edit_note(pill: ReactionPill, text: String, key: &str) -> Div {
    v_flex()
        .max_w_full()
        .gap(px(4.))
        .p(px(PILL_PADDING))
        .rounded(px(EDIT_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(|| REACTION_PILL.into())
        .child(
            h_flex()
                .gap(px(PILL_GAP))
                .items_center()
                .text_size(px(PILL_TEXT_SIZE))
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::text_muted())
                        .child(format!("{}: {}", pill.agent, pill.label)),
                )
                .children(pill_links(&pill, key)),
        )
        .child(
            div()
                .text_size(px(EDIT_TEXT_SIZE))
                .text_color(theme::text())
                .child(text),
        )
}

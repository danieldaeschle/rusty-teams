use std::rc::Rc;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use crate::spoken::{SpokenControl as _, joined, read_text};
use crate::theme;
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
    /// How the message starts, which tells the buttons of several messages apart.
    pub message: String,
    pub accept: PillAction,
    pub discard: PillAction,
}

impl ReactionPill {
    fn words(&self) -> String {
        format!("{}: {}", self.agent, self.label)
    }
}

fn pill_link(
    id: String,
    label: String,
    asked: String,
    color: Hsla,
    action: PillAction,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .button_named(joined([label.clone(), asked]))
        .flex_none()
        .cursor_pointer()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .hover(|link| link.underline())
        .child(label)
        .on_press(move |_, window, cx| action(window, cx))
}

fn pill_links(pill: &ReactionPill, key: &str) -> [Stateful<Div>; 2] {
    let asked = joined([pill.words(), pill.message.clone()]);
    [
        pill_link(
            format!("reaction-accept-{key}"),
            tr("notify.accept"),
            asked.clone(),
            theme::accent_text(),
            pill.accept.clone(),
        ),
        pill_link(
            format!("reaction-discard-{key}"),
            tr("proposal.discard"),
            asked,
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
            read_text(format!("reaction-asked-{key}"), pill.words())
                .flex_none()
                .text_color(theme::text_muted()),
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
            read_text(format!("reaction-asked-{key}"), pill.words())
                .text_size(px(PILL_TEXT_SIZE))
                .text_color(theme::text_muted()),
        )
        .child(
            read_text(format!("reaction-new-text-{key}"), text)
                .text_size(px(EDIT_TEXT_SIZE))
                .text_color(theme::text()),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(PILL_GAP))
                .text_size(px(PILL_TEXT_SIZE))
                .children(pill_links(&pill, key)),
        )
}

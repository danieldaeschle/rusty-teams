use std::ops::Range;

use crate::i18n::tr;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::image_memory::bounded;
use super::widgets::symbol;
use crate::data::Directory;
use crate::emoji::Suggestion;
use crate::emoticons;
use crate::theme::{self, ElevatedSurface as _};
use app_ui_kit::emoji::fluent;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use app_ui_kit::suggestions::{SuggestionList, Suggestions as _};

pub const LIMIT: usize = 40;
const WIDTH: f32 = 300.;
const ROW_HEIGHT: f32 = 32.;
const VISIBLE_ROWS: usize = 7;
const HINT_HEIGHT: f32 = 28.;
const ALIAS_MAX_WIDTH: f32 = 120.;

pub struct EmojiPopup {
    pub range: Range<usize>,
    pub query: String,
    pub matches: Vec<Suggestion>,
    pub highlighted: usize,
    pub skin_tone: u8,
    navigated: bool,
    scroll: ScrollHandle,
}

impl EmojiPopup {
    pub fn new(
        range: Range<usize>,
        query: String,
        mut matches: Vec<Suggestion>,
        skin_tone: u8,
        previous: Option<&Self>,
    ) -> Self {
        let selection = previous
            .filter(|popup| popup.navigated && popup.range == range && popup.query == query)
            .and_then(Self::selected)
            .and_then(|selected| {
                matches.iter().position(|found| match (selected, found) {
                    (Suggestion::BuiltIn(a), Suggestion::BuiltIn(b)) => a.glyph == b.glyph,
                    (Suggestion::Custom { key: a, .. }, Suggestion::Custom { key: b, .. }) => {
                        a == b
                    }
                    _ => false,
                })
            });
        let scroll = ScrollHandle::new();
        let highlighted = selection.map_or(0, |index| {
            // A new page of custom matches can push the user's choice past the limit.
            let target = index.min(LIMIT - 1);
            matches.swap(index, target);
            scroll.scroll_to_item(target);
            target
        });
        matches.truncate(LIMIT);
        EmojiPopup {
            range,
            query,
            matches,
            highlighted,
            skin_tone,
            navigated: selection.is_some(),
            scroll,
        }
    }

    pub fn move_highlight(&mut self, delta: isize) {
        let count = self.matches.len() as isize;
        if count > 0 {
            self.navigated = true;
            self.highlighted = (self.highlighted as isize + delta).rem_euclid(count) as usize;
            self.scroll.scroll_to_item(self.highlighted);
        }
    }

    pub fn selected(&self) -> Option<&Suggestion> {
        self.matches.get(self.highlighted)
    }
}

fn highlighted_text(text: String, highlight: Range<usize>, size: f32, color: Hsla) -> Div {
    let marks = text
        .get(highlight.clone())
        .filter(|marked| !marked.is_empty())
        .map(|_| {
            (
                highlight,
                HighlightStyle {
                    color: Some(theme::accent_text()),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                },
            )
        });
    div()
        .min_w_0()
        .truncate()
        .text_size(px(size))
        .text_color(color)
        .child(StyledText::new(text).with_highlights(marks))
}

pub fn custom_image(key: &str, directory: &Directory, size: f32) -> AnyElement {
    let Some(emoji) = chatsvc::custom_emoji(key) else {
        return div().into_any_element();
    };
    match directory.image(&emoji.image_url()) {
        // An `img` without an id keeps its first frame: gpui only plays animations for elements with state.
        Some(image) => img(bounded(image.path.clone()))
            .id(ElementId::Name(
                format!("custom-emoji-{}", emoji.object_id).into(),
            ))
            .size(px(size))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => div()
            .truncate()
            .text_size(theme::text_small())
            .child(format!(":{}:", emoji.name))
            .into_any_element(),
    }
}

/// The emoji as the sent message shows it: the picture of Teams, else the one the app brings, else
/// the glyph, also while the picture loads.
pub fn glyph_image(glyph: &str, size: f32, directory: &Directory) -> AnyElement {
    let of_teams = emoticons::still_image_url(glyph)
        .and_then(|url| directory.image(&url))
        .map(|image| bounded(image.path.clone()));
    let bundled = || {
        let path = fluent::picture_path(glyph)?;
        Some(ImageSource::Resource(Resource::Embedded(path.into())))
    };
    match of_teams.or_else(bundled) {
        Some(source) => img(source)
            .size(px(size))
            .flex_none()
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => div()
            .flex_none()
            .text_size(px(size * 0.8))
            .line_height(px(size))
            .font_family(theme::EMOJI_FONT_FAMILY)
            .child(emoticons::emoji_presentation(glyph))
            .into_any_element(),
    }
}

/// The name of an emoji, and the word that was found when it is another one.
fn spoken_emoji(found: &Suggestion) -> String {
    let (name, alias) = match found {
        Suggestion::BuiltIn(found) => (found.code, found.alias.unwrap_or_default()),
        Suggestion::Custom { key, .. } => (custom_name(key), ""),
    };
    joined([name.replace('_', " "), alias.to_owned()])
}

fn custom_name(key: &str) -> &str {
    chatsvc::custom_emoji(key).map_or(key, |emoji| emoji.name)
}

fn row(
    index: usize,
    found: &Suggestion,
    selected: bool,
    skin_tone: u8,
    directory: &Directory,
) -> Stateful<Div> {
    let (name, alias, highlight, recent, picture) = match found {
        Suggestion::BuiltIn(found) => (
            found.code,
            found.alias,
            &found.highlight,
            found.recent,
            glyph_image(
                &emoticons::with_tone(found.glyph, skin_tone),
                20.,
                directory,
            ),
        ),
        Suggestion::Custom {
            key,
            highlight,
            recent,
        } => (
            custom_name(key),
            None,
            highlight,
            *recent,
            custom_image(key, directory, 20.),
        ),
    };
    let code = format!(":{name}:");
    let code_highlight = if alias.is_none() {
        highlight.start.saturating_add(1)..highlight.end.saturating_add(1)
    } else {
        0..0
    };
    h_flex()
        .id(ElementId::Name(format!("emoji-row-{index}").into()))
        .relative()
        .flex_none()
        .h(px(ROW_HEIGHT))
        .pl(px(8.))
        .pr(px(10.))
        .gap(px(8.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .suggestion_row(spoken_emoji(found), index, selected)
        .when(selected, |row| {
            row.bg(theme::surface_raised()).child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .rounded_l(px(6.))
                    .bg(theme::accent()),
            )
        })
        .when(!selected, |row| row.hover(|row| row.bg(theme::row_hover())))
        .child(
            h_flex()
                .w(px(28.))
                .flex_none()
                .justify_center()
                .child(picture),
        )
        .child(highlighted_text(code, code_highlight, 13., theme::text()))
        .when(recent, |row| {
            row.child(symbol("schedule", 12., theme::text_muted()))
        })
        .child(div().flex_1())
        .when_some(alias, |row, alias| {
            row.child(
                highlighted_text(
                    alias.to_owned(),
                    highlight.clone(),
                    11.5,
                    theme::text_muted(),
                )
                .flex_none()
                .max_w(px(ALIAS_MAX_WIDTH)),
            )
        })
}

fn key(label: impl Into<SharedString>) -> Div {
    let label: SharedString = label.into();
    div()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(theme::popup_hover())
        .text_size(px(10.))
        .text_color(theme::text())
        .child(label)
}

fn hint() -> Div {
    h_flex()
        .h(px(HINT_HEIGHT))
        .mt(px(4.))
        .px(px(8.))
        .gap(px(6.))
        .items_center()
        .text_size(theme::text_caption())
        .text_color(theme::text_muted())
        .child(key("↑↓"))
        .child(tr("emoji_popup.select"))
        .child(key("Tab"))
        .child(key(tr("shortcuts.key.enter")))
        .child(tr("emoji_popup.insert"))
        .child(key(tr("shortcuts.key.escape")))
        .child(tr("emoji_popup.close"))
}

/// Bottom-left corner sits above `anchor`, the colon's top-left in window coordinates.
pub fn render(
    popup: &EmojiPopup,
    directory: &Directory,
    anchor: Option<Point<Pixels>>,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_pick = std::rc::Rc::new(on_pick);
    let rows = popup.matches.iter().enumerate().map(|(index, found)| {
        let on_pick = on_pick.clone();
        row(
            index,
            found,
            index == popup.highlighted,
            popup.skin_tone,
            directory,
        )
        .on_press(move |_, window, cx| on_pick(index, window, cx))
    });
    let spoken = popup.selected().map(spoken_emoji).unwrap_or_default();
    let visible = popup.matches.len().min(VISIBLE_ROWS) as f32;
    let panel = v_flex()
        .id("emoji-popup")
        .w(px(WIDTH))
        .p(px(4.))
        .rounded(px(10.))
        .flyout_surface()
        .occlude()
        .suggestion_list(SuggestionList {
            name: tr("fun_picker.tab_emoji"),
            count: popup.matches.len(),
            highlighted: Some(popup.highlighted),
            spoken,
        })
        .child(
            v_flex()
                .id("emoji-rows")
                .max_h(px(ROW_HEIGHT * visible))
                .overflow_y_scrollbar()
                .track_scroll(&popup.scroll)
                .children(rows),
        )
        .child(hint());
    match anchor {
        Some(anchor) => deferred(
            anchored()
                .position(anchor - point(px(12.), px(6.)))
                .anchor(Anchor::BottomLeft)
                .snap_to_window_with_margin(px(8.))
                .child(panel),
        )
        .into_any_element(),
        None => div()
            .absolute()
            .bottom(relative(1.))
            .left_0()
            .mb(px(6.))
            .child(panel)
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::row;
    use crate::data::Directory;
    use crate::emoji::Suggestion;

    #[test]
    fn custom_emoji_row_does_not_panic_on_malformed_or_missing_key() {
        let directory = Directory::default();
        let invalid = Suggestion::Custom {
            key: "not-a-valid-custom-key".to_owned(),
            highlight: 0..3,
            recent: false,
        };
        let _ = row(0, &invalid, false, 0, &directory);
    }
}

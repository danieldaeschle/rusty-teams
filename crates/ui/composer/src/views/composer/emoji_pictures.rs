//! Emoji in the message box look like in the sent message: each one that has a picture there gets
//! a token over it, which keeps the emoji as its text.

use app_ui_kit::emoji::fluent;
use gpui_kit::component::input::{InlineToken, InlineTokenContext, InputContent, TextareaState};

use super::*;
use crate::data::Directory;
use crate::emoticons;
use crate::views::emoji_popup::glyph_image;

const PREFIX: &str = "emoji:";
const SIZE: f32 = 20.;
/// Each token is an edit of its own, so a wall of emoji keeps its glyphs.
const MAX_PICTURES: usize = 200;

fn glyph(token: &InlineToken) -> Option<&str> {
    token.id().strip_prefix(PREFIX)
}

fn token(glyph: &str) -> InlineToken {
    InlineToken::new(format!("{PREFIX}{glyph}"), glyph.to_owned())
}

fn has_picture(glyph: &str) -> bool {
    emoticons::still_image_url(glyph).is_some() || fluent::picture_path(glyph).is_some()
}

/// The emoji of a text that show as a picture once it is sent.
pub(super) fn pictures(text: &str) -> Vec<Range<usize>> {
    let mut ranges = app_ui_kit::render::elements::emoji_glyph_ranges(text);
    ranges.retain(|range| has_picture(&text[range.clone()]));
    if ranges.len() > MAX_PICTURES {
        ranges.clear();
    }
    ranges
}

fn is_code(draft: &Draft, range: &Range<usize>) -> bool {
    // A mark that starts with the emoji does not hold its first position.
    draft.in_code(range.start) || draft.in_code(range.start + 1)
}

fn overlaps(one: &Range<usize>, two: &Range<usize>) -> bool {
    one.start < two.end && two.start < one.end
}

/// The content with a token over each emoji that has none yet.
pub(super) fn with_pictures(mut content: InputContent) -> InputContent {
    let text = content.text().to_owned();
    for range in pictures(&text) {
        let taken = content
            .tokens()
            .iter()
            .any(|span| overlaps(&span.range(), &range));
        if !taken
            && let Ok(next) = content
                .clone()
                .with_token(range.clone(), token(&text[range]))
        {
            content = next;
        }
    }
    content
}

pub(super) fn add_pictures(
    input: &Entity<TextareaState>,
    skip: impl Fn(&Range<usize>) -> bool,
    window: &mut Window,
    cx: &mut Context<Composer>,
) {
    let state = input.read(cx);
    let text = state.value().to_string();
    let missing: Vec<Range<usize>> = pictures(&text)
        .into_iter()
        .filter(|range| {
            let mut spans = state.tokens().iter();
            !skip(range) && !spans.any(|span| overlaps(&span.range(), range))
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    input.update(cx, |state, cx| {
        let selection = state.selected_range();
        for range in missing {
            let token = token(&text[range.clone()]);
            // While an input method composes there are no tokens. The next change brings them.
            if state
                .replace_range_with_token(range, token, window, cx)
                .is_err()
            {
                break;
            }
        }
        state.set_selected_range(selection, cx);
    });
}

/// The picture of an emoji token. None for every other token.
pub(super) fn render(context: &InlineTokenContext, directory: &Directory) -> Option<AnyElement> {
    let glyph = glyph(context.token())?;
    Some(
        div()
            .h(context.line_height())
            .flex()
            .items_center()
            .when(context.is_selected(), |cell| cell.bg(theme::selection()))
            .child(glyph_image(glyph, SIZE, directory))
            .into_any_element(),
    )
}

impl Composer {
    pub(super) fn sync_emoji_pictures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().as_ref() != self.draft.text() {
            return;
        }
        self.drop_pictures_in_code(window, cx);
        let draft = &self.draft;
        add_pictures(&self.input, |range| is_code(draft, range), window, cx);
        self.request_glyph_pictures(cx);
    }

    /// Text can become code after its emoji got their pictures. Code is sent as it is.
    fn drop_pictures_in_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let in_code: Vec<(Range<usize>, String)> = state
            .tokens()
            .iter()
            .filter(|span| is_code(&self.draft, &span.range()))
            .filter_map(|span| Some((span.range(), glyph(span.token())?.to_owned())))
            .collect();
        if in_code.is_empty() {
            return;
        }
        self.input.update(cx, |state, cx| {
            let selection = state.selected_range();
            state.apply_edits(&in_code, window, cx);
            state.set_selected_range(selection, cx);
        });
    }

    pub(super) fn request_glyph_pictures(&self, cx: &mut Context<Self>) {
        let text = self.draft.text();
        let glyphs = pictures(text).into_iter().map(|range| &text[range]);
        self.request_pictures_of(glyphs, cx);
    }

    pub(super) fn request_pictures_of<'a>(
        &self,
        glyphs: impl Iterator<Item = &'a str>,
        cx: &mut Context<Self>,
    ) {
        let directory = &self.app.read(cx).directory;
        let urls: HashSet<String> = glyphs
            .filter_map(emoticons::still_image_url)
            .filter(|url| directory.image(url).is_none())
            .collect();
        if urls.is_empty() {
            return;
        }
        let image = |url: String| teams_core::ImageRef {
            id: url.clone(),
            url,
            width: None,
            height: None,
            alt: None,
        };
        let images = urls.into_iter().map(image).collect();
        self.app
            .update(cx, |state, cx| state.request_images(images, cx));
    }

    pub(super) fn shows_emoji_pictures(&self, cx: &App) -> bool {
        let mut tokens = self.input.read(cx).tokens().iter();
        tokens.any(|span| glyph(span.token()).is_some())
    }
}

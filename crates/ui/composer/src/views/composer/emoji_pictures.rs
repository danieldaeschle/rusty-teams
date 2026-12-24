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

/// The content of `draft` with a token over each emoji that has none yet.
pub(super) fn with_pictures(mut content: InputContent, draft: &Draft) -> InputContent {
    let text = content.text().to_owned();
    for range in wanted(draft) {
        let mut spans = content.tokens().iter();
        if !spans.any(|span| overlaps(&span.range(), &range))
            && let Ok(next) = content
                .clone()
                .with_token(range.clone(), token(&text[range]))
        {
            content = next;
        }
    }
    content
}

/// Code is sent as it is, so its emoji stay glyphs.
fn wanted(draft: &Draft) -> Vec<Range<usize>> {
    let mut ranges = pictures(draft.text());
    ranges.retain(|range| !is_code(draft, range));
    ranges
}

/// Makes the pictures in `input` follow its text and formats, which are those of `draft`.
fn sync(
    input: &Entity<TextareaState>,
    draft: &Draft,
    window: &mut Window,
    cx: &mut Context<Composer>,
) {
    let state = input.read(cx);
    let text = draft.text();
    if state.value().as_ref() != text {
        return;
    }
    let wanted = wanted(draft);
    let is_right = |range: &Range<usize>, glyph: &str| {
        wanted.contains(range) && text.get(range.clone()) == Some(glyph)
    };
    let mut kept = Vec::new();
    let mut stale = Vec::new();
    for span in state.tokens() {
        let range = span.range();
        match glyph(span.token()) {
            Some(glyph) if !is_right(&range, glyph) => {
                let plain = text[range.clone()].to_owned();
                stale.push((range, plain));
            }
            _ => kept.push(range),
        }
    }
    let missing: Vec<Range<usize>> = wanted
        .into_iter()
        .filter(|range| !kept.iter().any(|kept| overlaps(kept, range)))
        .collect();
    if stale.is_empty() && missing.is_empty() {
        return;
    }
    input.update(cx, |state, cx| {
        let selection = state.selected_range();
        if !stale.is_empty() {
            // Text that replaces a token has none.
            state.apply_edits(&stale, window, cx);
        }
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
    /// The text around the tables.
    pub(super) fn sync_text_pictures(&self, window: &mut Window, cx: &mut Context<Self>) {
        sync(&self.input, &self.draft, window, cx);
        self.request_glyph_pictures(cx);
    }

    /// The text and every table cell.
    pub(super) fn sync_emoji_pictures(&self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, draft) in self.cell_drafts(cx) {
            sync(&input, &draft, window, cx);
        }
        self.sync_text_pictures(window, cx);
    }

    pub(super) fn sync_cell_pictures(
        &self,
        input: &Entity<TextareaState>,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        sync(input, draft, window, cx);
        self.request_glyph_pictures(cx);
    }

    pub(super) fn request_glyph_pictures(&self, cx: &mut Context<Self>) {
        let glyphs = self.shown_glyphs(cx);
        self.request_pictures_of(glyphs.iter().map(String::as_str), cx);
    }

    pub(super) fn shows_emoji_pictures(&self, cx: &App) -> bool {
        !self.shown_glyphs(cx).is_empty()
    }

    fn shown_glyphs(&self, cx: &App) -> HashSet<String> {
        std::iter::once(&self.input)
            .chain(self.cell_inputs())
            .flat_map(|input| input.read(cx).tokens())
            .filter_map(|span| Some(glyph(span.token())?.to_owned()))
            .collect()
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
}

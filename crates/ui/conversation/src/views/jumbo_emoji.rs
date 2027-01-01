use std::collections::HashMap;
use std::time::Instant;

use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::JumboEmoji;

use super::image_memory;
use crate::emoticons::{self, StripLoader};
use crate::theme;

const EMOTICON_SIZE: f32 = 50.;
const GLYPH_SIZE: f32 = 40.;
const EMOTICON_GAP: f32 = 4.;
/// When each big emoji started its one play. Kept for the app's lifetime, so rows that
/// are laid out off screen or rebuilt keep their start and a reopened chat does not replay.
#[derive(Default)]
struct PlayedEmoticons(HashMap<ElementId, Instant>);

impl Global for PlayedEmoticons {}

/// Server message id of a sent message to the key its pending row had, so the big emoji
/// keeps playing across the swap from the pending row to the server copy.
#[derive(Default)]
struct SentEmoticonKeys(HashMap<String, String>);

impl Global for SentEmoticonKeys {}

pub fn hand_over_sent(pending_key: &str, message_id: &str, cx: &mut App) {
    cx.default_global::<SentEmoticonKeys>()
        .0
        .insert(message_id.to_owned(), pending_key.to_owned());
}

fn played_at(id: &ElementId, cx: &App) -> Option<Instant> {
    cx.try_global::<PlayedEmoticons>()?.0.get(id).copied()
}

#[derive(IntoElement)]
struct JumboEmoticon {
    id: ElementId,
    emoji: JumboEmoji,
}

/// An emoji without a Teams picture: its Fluent Emoji 3D picture if there is one, else the font.
/// The font glyph stands in while the picture loads or if it cannot.
fn glyph(emoji: &JumboEmoji) -> AnyElement {
    let Some(path) = app_ui_kit::emoji::fluent::picture_path(&emoji.glyph) else {
        return font_glyph(&emoji.glyph);
    };
    let (loading, fallback) = (emoji.glyph.clone(), emoji.glyph.clone());
    img(SharedString::from(path))
        .size(px(EMOTICON_SIZE))
        .flex_none()
        .with_loading(move || font_glyph(&loading))
        .with_fallback(move || font_glyph(&fallback))
        .into_any_element()
}

fn font_glyph(glyph: &str) -> AnyElement {
    div()
        .h(px(EMOTICON_SIZE))
        .flex()
        .items_center()
        .text_size(px(GLYPH_SIZE))
        .font_family(theme::EMOJI_FONT_FAMILY)
        .text_color(theme::text())
        .child(emoticons::jumbo_presentation(glyph))
        .into_any_element()
}

impl RenderOnce for JumboEmoticon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(resolved) = emoticons::resolve(self.emoji.id.as_deref(), &self.emoji.glyph) else {
            return glyph(&self.emoji);
        };
        let strip = match window.use_asset::<StripLoader>(&resolved.strip_source(), cx) {
            Some(Ok(strip)) => strip,
            Some(Err(_)) => return glyph(&self.emoji),
            None => return div().size(px(EMOTICON_SIZE)).into_any_element(),
        };
        let now = Instant::now();
        let playing = match played_at(&self.id, cx) {
            Some(started) => now.duration_since(started) < resolved.loop_duration(),
            None => window.is_window_active(),
        };
        let animated = (playing && !cx.reduce_motion())
            .then(|| image_memory::strip(&strip, window, cx))
            .flatten();
        // The one play starts when there is something to play.
        if animated.is_some() {
            cx.default_global::<PlayedEmoticons>()
                .0
                .entry(self.id.clone())
                .or_insert(now);
        }
        let image = animated.unwrap_or_else(|| strip.still.clone());
        let image_id = ElementId::Name(format!("{}-image", self.id).into());
        div()
            .id(self.id.clone())
            .size(px(EMOTICON_SIZE))
            .flex_none()
            .on_hover({
                let id = self.id;
                move |hovered, window, cx| {
                    if *hovered {
                        cx.default_global::<PlayedEmoticons>()
                            .0
                            .insert(id.clone(), Instant::now());
                        window.refresh();
                    }
                }
            })
            .child(img(ImageSource::Render(image)).id(image_id).size_full())
            .into_any_element()
    }
}

pub fn jumbo_row(
    message_key: &str,
    jumbo: &[JumboEmoji],
    own: bool,
    directory: &crate::data::Directory,
    cx: &App,
) -> Div {
    let message_key = cx
        .try_global::<SentEmoticonKeys>()
        .and_then(|sent| sent.0.get(message_key))
        .map_or(message_key, String::as_str);
    h_flex()
        .gap(px(EMOTICON_GAP))
        .when(own, |row| row.justify_end())
        .children(jumbo.iter().enumerate().map(|(index, emoji)| {
            if let Some(key) = emoji
                .id
                .as_deref()
                .filter(|key| chatsvc::custom_emoji(key).is_some())
            {
                return super::emoji_popup::custom_image(key, directory, EMOTICON_SIZE);
            }
            JumboEmoticon {
                id: ElementId::Name(format!("jumbo-{message_key}-{index}").into()),
                emoji: emoji.clone(),
            }
            .into_any_element()
        }))
}

#[cfg(test)]
mod tests {
    use super::{JumboEmoji, JumboEmoticon, played_at};
    use gpui_kit::http_client::{FakeHttpClient, Response};
    use gpui_kit::{Context, ElementId, IntoElement, Render, TestAppContext, Window};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PICTURE: &[u8] = include_bytes!("../../../../app/assets/fluent-emoji/23f3.png");

    struct Row;

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            JumboEmoticon {
                id: "jumbo-1-0".into(),
                emoji: JumboEmoji {
                    id: Some("heart".to_owned()),
                    glyph: "\u{2764}".to_owned(),
                },
            }
        }
    }

    #[gpui_kit::test]
    fn a_big_emoji_is_downloaded_and_started_once(cx: &mut TestAppContext) {
        let downloads = Arc::new(AtomicUsize::new(0));
        let id: ElementId = "jumbo-1-0".into();
        cx.update(|cx| {
            let downloads = downloads.clone();
            cx.set_http_client(FakeHttpClient::create(move |_| {
                downloads.fetch_add(1, Ordering::SeqCst);
                async { Ok(Response::new(PICTURE.to_vec().into())) }
            }));
        });
        let (_, cx) = cx.add_window_view(|_, _| Row);
        cx.run_until_parked();
        let started = cx.update(|_, cx| played_at(&id, cx));
        assert!(started.is_some(), "it played");

        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| played_at(&id, cx)), started);
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
    }
}

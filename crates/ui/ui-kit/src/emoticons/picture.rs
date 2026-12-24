use gpui_kit::*;

use super::{StripLoader, emoji_presentation, resolve, still_image_url};
use crate::emoji::fluent;
use crate::render::paint_inline_frames;
use crate::theme;

pub fn picture(glyph: &str, side: f32) -> impl IntoElement {
    tile(glyph, side, true)
}

/// Grids can show hundreds of cells. Fetch animation strips only on hover.
pub fn thumbnail(glyph: &str, side: f32) -> impl IntoElement {
    tile(glyph, side, false)
}

fn tile(glyph: &str, side: f32, animate: bool) -> impl IntoElement {
    let glyph = emoji_presentation(glyph);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let play = animate || bounds.contains(&window.mouse_position());
            paint(&glyph, bounds, play, window, cx);
        },
    )
    .size(px(side))
    .flex_none()
}

fn paint(glyph: &str, bounds: Bounds<Pixels>, play: bool, window: &mut Window, cx: &mut App) {
    if !bounds.intersects(&window.content_mask().bounds) {
        return;
    }
    let side = bounds.size.width.min(bounds.size.height);
    let center = point(bounds.center().x, bounds.top());
    let animation = if play && !cx.reduce_motion() && window.is_window_active() {
        resolve(None, glyph).map_or(Artwork::Unavailable, |emoji| {
            Artwork::from_asset(
                window
                    .use_asset::<StripLoader>(&emoji.strip_source(), cx)
                    .map(|result| result.map(|strip| strip.animated.clone())),
            )
        })
    } else {
        Artwork::Unavailable
    };
    let artwork = animation.or_still(|| {
        let source = still_image_url(glyph)
            .map(|url| Resource::Uri(url.into()))
            .or_else(|| fluent::picture_path(glyph).map(|path| Resource::Embedded(path.into())));
        source.map_or(Artwork::Unavailable, |source| {
            Artwork::from_asset(window.use_asset::<ImgResourceLoader>(&source, cx))
        })
    });
    match artwork {
        Artwork::Ready(image) => {
            if paint_inline_frames(image, center, bounds.size.height, side, window, cx) {
                return;
            }
        }
        Artwork::Loading => {
            // Keep the tile stable until use_asset schedules the next paint.
            let radius = side / 4.;
            let dot = Bounds::new(
                bounds.center() - point(radius, radius),
                size(radius * 2., radius * 2.),
            );
            window.paint_quad(fill(dot, theme::border()).corner_radii(radius));
            return;
        }
        Artwork::Unavailable => {}
    }

    // Preserve readable emoji offline or when the catalogs have no artwork.
    let style = window.text_style();
    let run = TextRun {
        len: glyph.len(),
        font: Font {
            family: theme::EMOJI_FONT_FAMILY.into(),
            ..style.font()
        },
        color: style.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(glyph.to_owned().into(), side, &[run], None);
    let _ = line.paint(
        bounds.origin,
        bounds.size.height,
        TextAlign::Center,
        Some(bounds.size.width),
        window,
        cx,
    );
}

#[derive(Debug, PartialEq)]
enum Artwork<T> {
    Loading,
    Ready(T),
    Unavailable,
}

impl<T> Artwork<T> {
    fn from_asset<E>(asset: Option<Result<T, E>>) -> Self {
        match asset {
            None => Self::Loading,
            Some(Ok(image)) => Self::Ready(image),
            Some(Err(_)) => Self::Unavailable,
        }
    }

    fn or_still(self, still: impl FnOnce() -> Self) -> Self {
        match self {
            Self::Ready(_) => self,
            Self::Unavailable => still(),
            Self::Loading => match still() {
                Self::Unavailable => Self::Loading,
                other => other,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Artwork::{self, *};

    #[test]
    fn cold_picker_waits_for_artwork_before_using_the_font() {
        let tile =
            |asset: Option<Result<u8, ()>>| Unavailable.or_still(|| Artwork::from_asset(asset));
        assert_eq!(tile(None), Loading);
        assert_eq!(tile(Some(Ok(1))), Ready(1));
        assert_eq!(tile(Some(Err(()))), Unavailable);
        assert_eq!(Unavailable::<u8>.or_still(|| Unavailable), Unavailable);
    }

    #[test]
    fn hover_keeps_the_still_until_animation_is_ready() {
        assert_eq!(Loading.or_still(|| Ready(1)), Ready(1));
        assert_eq!(Loading::<u8>.or_still(|| Unavailable), Loading);
        assert_eq!(
            Ready(2).or_still(|| panic!("unnecessary still request")),
            Ready(2)
        );
    }
}

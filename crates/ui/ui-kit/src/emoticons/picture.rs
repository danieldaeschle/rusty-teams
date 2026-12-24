use gpui_kit::*;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation as _;

use super::{StripLoader, StripSource, emoji_presentation, resolve, still_image_url};
use crate::emoji::fluent;
use crate::image_memory;
use crate::render::paint_inline_frames;
use crate::theme;

/// A reaction can group several skin tones in one label.
pub fn reaction_label(label: &str, side: f32) -> impl IntoElement {
    gpui_kit::component::h_flex()
        .flex_none()
        .children(reaction_glyphs(label).map(|glyph| picture(glyph, side)))
}

fn reaction_glyphs(label: &str) -> impl Iterator<Item = &str> {
    label.graphemes(true)
}

pub fn picture(glyph: &str, side: f32) -> impl IntoElement {
    let glyph = emoji_presentation(glyph);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            // The parent cell also has padding. Moving from that padding into
            // the picture must start playback even when the cell stays hovered.
            let visible = bounds.intersect(&window.content_mask().bounds);
            if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
                return;
            }
            let play = visible.contains(&window.mouse_position());
            let view = window.current_view();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && visible.contains(&event.position) != play {
                    cx.notify(view);
                }
            });
            paint(&glyph, bounds, play, window, cx);
        },
    )
    .size(px(side))
    .flex_none()
}

/// Where a Teams still stands in the app's picture cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Still {
    /// On disk at this path.
    Ready(PathBuf),
    /// Asked for; the view that drew it is redrawn when it arrives.
    Pending,
    /// Failed, refused or nobody to ask: draw the bundled picture or the font.
    Unavailable,
}

/// The app's picture cache, as [`picture`] sees it. The app registers one with [`set_still_source`].
pub trait StillSource: 'static {
    /// What the cache knows about `url` now. Asks for it when it is missing, and redraws `view` when it arrives.
    fn still(&mut self, url: &str, view: EntityId, cx: &mut App) -> Still;
}

struct Stills(Box<dyn StillSource>);
impl Global for Stills {}

/// Makes [`picture`] take its Teams stills from `source`. Without one it never downloads: tests and previews fall back.
pub fn set_still_source(source: impl StillSource, cx: &mut App) {
    cx.set_global(Stills(Box::new(source)));
}

fn source_still(url: &str, view: EntityId, cx: &mut App) -> Still {
    if !cx.has_global::<Stills>() {
        return Still::Unavailable;
    }
    cx.update_global::<Stills, _>(|stills, cx| stills.0.still(url, view, cx))
}

// Picker eviction must leave the same emoji playing in a jumbo message alone.
enum HoverStrip {}
impl Asset for HoverStrip {
    type Source = StripSource;
    type Output = <StripLoader as Asset>::Output;
    fn load(
        source: StripSource,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        StripLoader::load(source, cx)
    }
}

// GPUI keeps completed assets (including errors) until explicitly evicted.
#[derive(Default)]
struct PickerCache {
    recent: VecDeque<StripSource>,
    failures: HashMap<u64, Instant>,
}
impl Global for PickerCache {}

impl PickerCache {
    fn touch(&mut self, source: &StripSource) -> Option<StripSource> {
        self.recent.retain(|s| s != source);
        self.recent.push_back(source.clone());
        if self.recent.len() > 8 {
            self.recent.pop_front()
        } else {
            None
        }
    }
}

fn load<A, T, E>(source: &A::Source, window: &mut Window, cx: &mut App) -> Option<Result<T, E>>
where
    A: Asset<Output = Result<T, E>>,
{
    let result = window.use_asset::<A>(source, cx);
    if matches!(result, Some(Err(_))) {
        let key = hash(&(std::any::TypeId::of::<A>(), source));
        let failures = &mut cx.default_global::<PickerCache>().failures;
        if failures.entry(key).or_insert_with(Instant::now).elapsed() >= Duration::from_secs(30) {
            failures.remove(&key);
            cx.remove_asset::<A>(source);
            return window.use_asset::<A>(source, cx);
        }
    }
    result
}

fn paint(glyph: &str, bounds: Bounds<Pixels>, play: bool, window: &mut Window, cx: &mut App) {
    let side = bounds.size.width.min(bounds.size.height);
    let center = point(bounds.center().x, bounds.top());
    let animation = if play && !cx.reduce_motion() && window.is_window_active() {
        resolve(None, glyph)
            .filter(|emoji| emoji.emoticon.frames > 1)
            .map_or(Artwork::Unavailable, |emoji| {
                let source = emoji.strip_source();
                if let Some(old) = cx.default_global::<PickerCache>().touch(&source) {
                    let retired = window.get_asset::<HoverStrip>(&old, cx);
                    cx.remove_asset::<HoverStrip>(&old);
                    if let Some(Ok(strip)) = retired {
                        // Invalidate cached scenes before freeing their atlas frames.
                        // Only animated frames are painted by the picker.
                        cx.refresh_windows();
                        cx.defer(move |cx| cx.drop_image(strip.animated.clone(), None));
                    }
                }
                Artwork::from_asset(
                    load::<HoverStrip, _, _>(&source, window, cx)
                        .map(|result| result.map(|strip| strip.animated.clone())),
                )
            })
    } else {
        Artwork::Unavailable
    };
    let artwork = animation.or_still(|| {
        if let Some(url) = still_image_url(glyph) {
            match source_still(&url, window.current_view(), cx) {
                Still::Ready(path) => {
                    return Artwork::from_asset(image_memory::bounded_path(&path, window, cx));
                }
                Still::Pending => return Artwork::Loading,
                Still::Unavailable => {}
            }
        }
        fluent::picture_path(glyph).map_or(Artwork::Unavailable, |path| {
            let source = Resource::Embedded(path.into());
            Artwork::from_asset(load::<ImgResourceLoader, _, _>(&source, window, cx))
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
    fn grouped_tones_get_separate_slots_and_joined_emoji_stay_whole() {
        assert_eq!(
            super::reaction_glyphs("👍🏻👍🏿👩‍💻").collect::<Vec<_>>(),
            ["👍🏻", "👍🏿", "👩‍💻"]
        );
    }

    #[test]
    fn hover_cache_evicts_old_strips_and_keeps_repeated_visits() {
        let mut cache = super::PickerCache::default();
        let mut source = super::resolve(None, "👍").unwrap().strip_source();
        for i in 0..10 {
            source.url = format!("demo-{i}").into();
            assert_eq!(cache.touch(&source).is_some(), i >= 8);
            assert!(cache.touch(&source).is_none());
        }
        assert_eq!(cache.recent.len(), 8);
    }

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

    struct FakeSource(std::rc::Rc<std::cell::RefCell<Vec<(String, gpui_kit::EntityId)>>>);

    impl super::StillSource for FakeSource {
        fn still(
            &mut self,
            url: &str,
            view: gpui_kit::EntityId,
            _: &mut gpui_kit::App,
        ) -> super::Still {
            self.0.borrow_mut().push((url.to_owned(), view));
            super::Still::Pending
        }
    }

    #[gpui_kit::test]
    fn no_source_means_no_still(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let view = cx.new(|_| ()).entity_id();
        cx.update(|cx| {
            assert_eq!(
                super::source_still("https://x/a.png", view, cx),
                super::Still::Unavailable
            )
        });
    }

    #[gpui_kit::test]
    fn the_source_is_asked_with_the_url_and_the_view(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let view = cx.new(|_| ()).entity_id();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            super::set_still_source(FakeSource(asked.clone()), cx);
            assert_eq!(
                super::source_still("https://x/a.png", view, cx),
                super::Still::Pending
            );
        });
        assert_eq!(*asked.borrow(), vec![("https://x/a.png".to_owned(), view)]);
    }
}

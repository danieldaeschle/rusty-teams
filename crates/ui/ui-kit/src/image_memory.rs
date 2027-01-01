use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AppContext, Context, Entity, EntityId, Global, ImageCacheError, ImageCacheItem,
    ImageSource, RenderImage, Resource, Window, hash,
};
use image::imageops::FilterType;
use image::{Frame, ImageFormat, ImageReader};

use crate::emoticons::Strip;

const BUDGET_BYTES: u64 = 48 * MEGABYTE;
const KEEP_RECENT: Duration = Duration::from_secs(10);
const REPORT_EVERY: Duration = Duration::from_secs(60);
const SWEEP_DELAY: Duration = Duration::from_secs(1);
const MEGABYTE: u64 = 1024 * 1024;
const PREVIEW_EDGE: u32 = 720;

/// An image source whose decoded pixels are freed again once the image has been off screen for a while and the budget is full.
pub fn bounded(source: impl Into<ImageSource>) -> ImageSource {
    match source.into() {
        ImageSource::Resource(resource) => ImageSource::Custom(Arc::new(move |window, cx| {
            load(Request::Full(&resource), window, cx)
        })),
        other => other,
    }
}

/// The [`bounded`] image of a file, for code that paints by hand: the same cache entry as `img(bounded(path))`,
/// so a picture drawn both ways is decoded once (including file-backed inline images in [`paint_inline_image`](crate::render::paint_inline_image)).
pub fn bounded_path(
    path: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    load(Request::Full(&path_resource(path)), window, cx)
}

/// Like [`bounded_path`], taking an existing [`Resource`] reference to avoid re-allocating an
/// `Arc<Path>` on each paint.
pub fn bounded_resource(
    resource: &Resource,
    window: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    load(Request::Full(resource), window, cx)
}

fn path_resource(path: &Path) -> Resource {
    Resource::Path(path.into())
}

/// Like [`bounded`], but a still picture is decoded scaled down to at most [`PREVIEW_EDGE`] pixels, for thumbnails of full-size photos.
pub fn preview(path: PathBuf) -> ImageSource {
    let path: Arc<Path> = path.into();
    ImageSource::Custom(Arc::new(move |window, cx| {
        load(Request::Preview(&path), window, cx)
    }))
}

/// The [`preview`] image of a file, for code that looks at the picture before it draws it.
pub fn preview_path(
    path: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    load(Request::Preview(&path.into()), window, cx)
}

/// The frames of a big emoji, or `None` while they are decoded. Ask only while it plays, so that they can go afterwards.
pub fn strip(strip: &Arc<Strip>, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    load(Request::Strip(strip), window, cx)?.ok()
}

#[derive(Clone, Copy)]
enum Request<'a> {
    Full(&'a Resource),
    Preview(&'a Arc<Path>),
    Strip(&'a Arc<Strip>),
}

struct SharedImages(Entity<BoundedImages>);

impl Global for SharedImages {}

pub fn cached_image(source: &ImageSource, cx: &App) -> Option<Arc<RenderImage>> {
    let ImageSource::Resource(resource) = source else {
        return None;
    };
    let images = cx.try_global::<SharedImages>()?.0.read(cx);
    let key = hash(resource);
    images.entries.get(&key)?.pixels.loaded()
}

/// Frees what is over budget once the pictures shown just now are old enough. The timer a load starts covers most views
/// that close. This is for a picture over budget that was evicted while on screen and put back by
/// [`BoundedImages::restore`], which schedules nothing.
pub fn trim_later(cx: &mut App) {
    if let Some(images) = cx
        .try_global::<SharedImages>()
        .map(|shared| shared.0.clone())
    {
        let handle = images.clone();
        images.update(cx, |images, cx| images.schedule_trim(&handle, cx));
    }
}

fn load(
    request: Request,
    window: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    let images = match cx.try_global::<SharedImages>() {
        Some(shared) => shared.0.clone(),
        None => {
            let images = cx.new(|_| BoundedImages::default());
            cx.set_global(SharedImages(images.clone()));
            images
        }
    };
    let handle = images.clone();
    images.update(cx, |images, cx| images.load(request, &handle, window, cx))
}

enum Pixels {
    Item(ImageCacheItem),
    Decoding { waiting: Vec<EntityId> },
    Decoded(Arc<RenderImage>),
}

impl Pixels {
    /// The decoded image, which may also be uploaded to a window's sprite atlas.
    fn loaded(&self) -> Option<Arc<RenderImage>> {
        match self {
            Pixels::Item(item) => item.get()?.ok(),
            Pixels::Decoding { .. } => None,
            Pixels::Decoded(image) => Some(image.clone()),
        }
    }

    /// Still decoding. A failed decode is not pending.
    fn pending(&self) -> bool {
        match self {
            Pixels::Item(item) => item.get().is_none(),
            Pixels::Decoding { .. } => true,
            Pixels::Decoded(_) => false,
        }
    }
}

struct Entry {
    pixels: Pixels,
    last_use: Instant,
    bytes: u64,
}

/// An evicted image whose texture a window may still show: a cached view replays its last frame's sprites without
/// calling [`load`], so the atlas tile must outlive the entry until no scene can reference it any more.
struct Retired {
    image: Arc<RenderImage>,
    bytes: u64,
}

#[derive(Default)]
struct BoundedImages {
    entries: HashMap<u64, Entry>,
    /// Evicted since the current sweep started; they join the next one.
    retired: HashMap<u64, Retired>,
    /// Retired images whose windows have all been refreshed; their textures are dropped when the sweep finishes.
    sweep: Option<HashMap<u64, Retired>>,
    sweep_scheduled: bool,
    trim_scheduled: bool,
    released_textures: u64,
    released_bytes: u64,
    last_report: Option<Instant>,
}

impl BoundedImages {
    fn load(
        &mut self,
        request: Request,
        handle: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let now = Instant::now();
        let key = match request {
            Request::Full(resource) => hash(resource),
            Request::Preview(path) => hash(&(path, PREVIEW_EDGE)),
            Request::Strip(strip) => hash(&strip.source),
        };
        self.restore(key, now, handle, cx);
        let new = !self.entries.contains_key(&key);
        let entry = self.entries.entry(key).or_insert_with(|| Entry {
            pixels: match request {
                Request::Full(resource) => Pixels::Item(ImageCacheItem::new(resource, cx)),
                Request::Preview(path) => {
                    start_preview(handle, key, path.clone(), cx);
                    Pixels::Decoding {
                        waiting: Vec::new(),
                    }
                }
                Request::Strip(strip) => {
                    start_strip(handle, key, strip.clone(), cx);
                    Pixels::Decoding {
                        waiting: Vec::new(),
                    }
                }
            },
            last_use: now,
            bytes: 0,
        });
        entry.last_use = now;
        let result = match &mut entry.pixels {
            Pixels::Item(item) => item.use_image(window),
            Pixels::Decoding { waiting } => {
                let view = window.current_view();
                if !waiting.contains(&view) {
                    waiting.push(view);
                }
                None
            }
            Pixels::Decoded(image) => Some(Ok(image.clone())),
        };
        if entry.bytes == 0
            && let Some(Ok(image)) = &result
        {
            entry.bytes = decoded_bytes(image);
            self.trim(now, handle, cx);
        }
        if new {
            self.schedule_trim(handle, cx);
        }
        result
    }

    /// Puts a retired image asked for again back into the cache and trims, since it counts against the budget again.
    /// It is the most recently used entry, so this trim never evicts it.
    fn restore(&mut self, key: u64, now: Instant, handle: &Entity<Self>, cx: &mut App) {
        if self.entries.contains_key(&key) {
            return;
        }
        let Some(retired) = self.revive(key) else {
            return;
        };
        self.entries.insert(
            key,
            Entry {
                pixels: Pixels::Decoded(retired.image),
                last_use: now,
                bytes: retired.bytes,
            },
        );
        self.trim(now, handle, cx);
    }

    /// Takes back an evicted image that is asked for again before its texture was dropped: the same pixels and tile.
    fn revive(&mut self, key: u64) -> Option<Retired> {
        self.retired
            .remove(&key)
            .or_else(|| self.sweep.as_mut()?.remove(&key))
    }

    fn finish_preview(
        &mut self,
        key: u64,
        path: Arc<Path>,
        decoded: Option<RenderImage>,
        cx: &mut App,
    ) {
        let pixels = match decoded {
            Some(image) => Pixels::Decoded(Arc::new(image)),
            None => Pixels::Item(ImageCacheItem::new(&Resource::Path(path), cx)),
        };
        self.finish_decode(key, pixels, cx);
    }

    fn finish_decode(&mut self, key: u64, pixels: Pixels, cx: &mut App) {
        let Some(entry) = self.entries.get_mut(&key) else {
            return;
        };
        if let Pixels::Decoding { waiting } = std::mem::replace(&mut entry.pixels, pixels) {
            for view in waiting {
                cx.notify(view);
            }
        }
    }

    /// Evicts the entries over budget. Their loaded images are retired, and a sweep drops their textures later.
    fn trim(&mut self, now: Instant, handle: &Entity<Self>, cx: &mut App) {
        self.count_decoded();
        // A pending entry holds no pixels yet, and a view may still wait for it.
        let sizes: Vec<(u64, Instant, u64)> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.pixels.pending())
            .map(|(key, entry)| (*key, entry.last_use, entry.bytes))
            .collect();
        for key in evictions(sizes, now) {
            if let Some(entry) = self.entries.remove(&key)
                && let Some(image) = entry.pixels.loaded()
            {
                self.retired.insert(
                    key,
                    Retired {
                        image,
                        bytes: entry.bytes,
                    },
                );
            }
        }
        self.schedule_sweep(handle, cx);
        if self
            .last_report
            .is_none_or(|last| now.duration_since(last) >= REPORT_EVERY)
        {
            self.last_report = Some(now);
            self.report();
        }
    }

    /// Counts the images that finished decoding after the last view asked for them.
    fn count_decoded(&mut self) {
        for entry in self.entries.values_mut().filter(|entry| entry.bytes == 0) {
            if let Some(image) = entry.pixels.loaded() {
                entry.bytes = decoded_bytes(&image);
            }
        }
    }

    /// Checks again every [`KEEP_RECENT`] while an image is still decoding or the budget is exceeded: [`Self::trim`]
    /// leaves recent images alone, and the next load that would trim them may never come.
    ///
    /// [`Self::restore`] must not call this. An image that stays on screen without a repaint counts as old, so it is
    /// evicted, and the refresh restores it; scheduling from there would redraw the windows for as long as it is shown.
    fn schedule_trim(&mut self, handle: &Entity<Self>, cx: &mut App) {
        if self.trim_scheduled {
            return;
        }
        self.count_decoded();
        let pending = self.entries.values().any(|entry| entry.pixels.pending());
        if !pending && self.bytes_used_since(None) <= BUDGET_BYTES {
            return;
        }
        self.trim_scheduled = true;
        after_delay(handle, KEEP_RECENT, cx, |images, cx| {
            let handle = cx.entity();
            images.trim_scheduled = false;
            images.count_decoded();
            // Images in use alone can exceed the budget, for example a large GIF that plays. Evicting the still
            // images beside it would not help, and the refresh would restore them each time.
            let now = Instant::now();
            if images.bytes_used_since(now.checked_sub(KEEP_RECENT)) <= BUDGET_BYTES {
                images.trim(now, &handle, cx);
            }
            images.schedule_trim(&handle, cx);
        });
    }

    /// The bytes of the images used after `since`, or of all images.
    fn bytes_used_since(&self, since: Option<Instant>) -> u64 {
        self.entries
            .values()
            .filter(|entry| since.is_none_or(|since| entry.last_use > since))
            .map(|entry| entry.bytes)
            .sum()
    }

    fn report(&self) {
        let kept_bytes: u64 = self.entries.values().map(|entry| entry.bytes).sum();
        let textures = self
            .entries
            .values()
            .filter(|entry| entry.pixels.loaded().is_some())
            .count();
        let pending = self
            .retired
            .values()
            .chain(self.sweep.iter().flat_map(|sweep| sweep.values()));
        let (pending_count, pending_bytes) = pending.fold((0, 0), |(count, bytes), retired| {
            (count + 1, bytes + retired.bytes)
        });
        app_base::diagnostics::record(&format!(
            "images: {} kept ({} MB, {} textures), {} textures ({} MB) waiting for release, {} textures ({} MB) released so far",
            self.entries.len(),
            kept_bytes / MEGABYTE,
            textures,
            pending_count,
            pending_bytes / MEGABYTE,
            self.released_textures,
            self.released_bytes / MEGABYTE
        ));
    }

    /// Starts a sweep after [`SWEEP_DELAY`], so evictions are batched and windows are refreshed at most about once a second.
    fn schedule_sweep(&mut self, handle: &Entity<Self>, cx: &mut App) {
        if self.sweep.is_some() || self.sweep_scheduled || self.retired.is_empty() {
            return;
        }
        self.sweep_scheduled = true;
        after_delay(handle, SWEEP_DELAY, cx, Self::start_sweep);
    }

    /// Refreshes every window, then drops the retired textures one [`SWEEP_DELAY`] later.
    ///
    /// Why that is safe: `refresh` marks a window dirty and refreshing until its next `draw`. A dirty window draws before
    /// it presents anything (window.rs, the frame request handler), and a refreshing draw repaints every view instead of
    /// replaying cached ones (view.rs). So after the refresh a window either has not drawn yet, and its next frame is
    /// built from scratch, or it has drawn, and its scene holds only images painted through [`load`] since, which revives
    /// any retired image it asks for (taking it out of the sweep). Either way no scene can show a texture the sweep drops.
    /// The delay only lets visible windows draw first, so an image still on screen is revived instead of decoded again.
    /// A hidden or minimized window that never draws does not hold the sweep up.
    fn start_sweep(&mut self, cx: &mut Context<Self>) {
        self.sweep_scheduled = false;
        if self.sweep.is_some() || self.retired.is_empty() {
            return;
        }
        for window in cx.windows() {
            // Fails for a window that is being updated right now (for example, drawing), where `refresh` may be ignored:
            // retry later.
            if window.update(cx, |_, window, _| window.refresh()).is_err() {
                let handle = cx.entity();
                self.schedule_sweep(&handle, cx);
                return;
            }
        }
        self.sweep = Some(std::mem::take(&mut self.retired));
        after_delay(&cx.entity(), SWEEP_DELAY, cx, Self::finish_sweep);
    }

    fn finish_sweep(&mut self, cx: &mut Context<Self>) {
        let Some(sweep) = &self.sweep else {
            return;
        };
        let images: Vec<Arc<RenderImage>> = sweep
            .values()
            .map(|retired| retired.image.clone())
            .collect();
        for window in cx.windows() {
            let images = images.clone();
            let dropped = window.update(cx, |_, window, _| {
                for image in images {
                    window.drop_image(image).ok();
                }
            });
            if dropped.is_err() {
                // That window is drawing right now. Dropping again where it already happened is a no-op.
                after_delay(&cx.entity(), SWEEP_DELAY, cx, Self::finish_sweep);
                return;
            }
        }
        if let Some(sweep) = self.sweep.take() {
            for retired in sweep.into_values() {
                self.released_textures += 1;
                self.released_bytes += retired.bytes;
            }
        }
        let handle = cx.entity();
        self.schedule_sweep(&handle, cx);
    }
}

fn after_delay(
    handle: &Entity<BoundedImages>,
    delay: Duration,
    cx: &mut App,
    step: fn(&mut BoundedImages, &mut Context<BoundedImages>),
) {
    let images = handle.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        images.update(cx, step).ok();
    })
    .detach();
}

fn start_preview(handle: &Entity<BoundedImages>, key: u64, path: Arc<Path>, cx: &mut App) {
    let images = handle.downgrade();
    cx.spawn(async move |cx| {
        let source = path.clone();
        let decoded = cx
            .background_executor()
            .spawn(async move { decode_preview(&source) })
            .await;
        images
            .update(cx, |images, cx| {
                images.finish_preview(key, path, decoded, cx)
            })
            .ok();
    })
    .detach();
}

fn start_strip(handle: &Entity<BoundedImages>, key: u64, strip: Arc<Strip>, cx: &mut App) {
    let images = handle.downgrade();
    cx.spawn(async move |cx| {
        let source = strip.clone();
        let decoded = cx
            .background_executor()
            .spawn(async move { source.decode() })
            .await;
        // The loader decoded the same bytes for the still, so this does not fail.
        let image = decoded.map_or_else(|| strip.still.clone(), Arc::new);
        images
            .update(cx, |images, cx| {
                images.finish_decode(key, Pixels::Decoded(image), cx)
            })
            .ok();
    })
    .detach();
}

fn decode_preview(path: &Path) -> Option<RenderImage> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    if !matches!(
        reader.format()?,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Bmp
    ) {
        return None;
    }
    let decoded = reader.decode().ok()?;
    let scaled = if decoded.width().max(decoded.height()) > PREVIEW_EDGE {
        decoded.resize(PREVIEW_EDGE, PREVIEW_EDGE, FilterType::Triangle)
    } else {
        decoded
    };
    let mut pixels = scaled.to_rgba8();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(RenderImage::new(vec![Frame::new(pixels)]))
}

fn decoded_bytes(image: &RenderImage) -> u64 {
    (0..image.frame_count())
        .map(|frame| {
            let size = image.size(frame);
            u64::from(size.width.0.max(0) as u32) * u64::from(size.height.0.max(0) as u32) * 4
        })
        .sum::<u64>()
        .max(1)
}

fn evictions(mut sizes: Vec<(u64, Instant, u64)>, now: Instant) -> Vec<u64> {
    let mut total: u64 = sizes.iter().map(|(_, _, bytes)| bytes).sum();
    sizes.sort_by_key(|(_, last_use, _)| *last_use);
    let mut evicted = Vec::new();
    for (key, last_use, bytes) in sizes {
        if total <= BUDGET_BYTES || now.duration_since(last_use) < KEEP_RECENT {
            break;
        }
        total -= bytes;
        evicted.push(key);
    }
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[test]
    fn the_oldest_images_go_until_the_rest_fits() {
        let now = Instant::now() + Duration::from_secs(600);
        let sizes = vec![
            (1, now - Duration::from_secs(300), 40 * MEGABYTE),
            (2, now - Duration::from_secs(200), 30 * MEGABYTE),
            (3, now - Duration::from_secs(100), 20 * MEGABYTE),
        ];
        assert_eq!(evictions(sizes, now), vec![1, 2]);
    }

    #[test]
    fn images_shown_just_now_stay_even_over_budget() {
        let now = Instant::now() + Duration::from_secs(600);
        let sizes = vec![
            (1, now - Duration::from_secs(2), 50 * MEGABYTE),
            (2, now, 50 * MEGABYTE),
        ];
        assert!(evictions(sizes, now).is_empty());
    }

    #[test]
    fn nothing_goes_under_budget() {
        let now = Instant::now() + Duration::from_secs(600);
        assert!(evictions(vec![(1, now - Duration::from_secs(300), MEGABYTE)], now).is_empty());
    }

    fn decoded(width: u32, height: u32) -> Pixels {
        let pixels = image::RgbaImage::new(width, height);
        Pixels::Decoded(Arc::new(RenderImage::new(vec![Frame::new(pixels)])))
    }

    fn retired(bytes: u64) -> Retired {
        Retired {
            image: decoded(1, 1).loaded().unwrap(),
            bytes,
        }
    }

    #[gpui_kit::test]
    fn an_evicted_image_waits_for_a_sweep_and_comes_back_unchanged(cx: &mut TestAppContext) {
        let now = Instant::now() + Duration::from_secs(600);
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            let old = decoded(1, 1);
            let old_id = old.loaded().unwrap().id;
            let entry = |pixels, age, bytes| Entry {
                pixels,
                last_use: now - Duration::from_secs(age),
                bytes,
            };
            images.entries.insert(1, entry(old, 300, 32 * MEGABYTE));
            let decoding = Pixels::Decoding {
                waiting: Vec::new(),
            };
            images.entries.insert(2, entry(decoding, 400, 0));
            images
                .entries
                .insert(3, entry(decoded(1, 1), 0, 32 * MEGABYTE));

            let handle = cx.entity();
            images.trim(now, &handle, cx);

            let mut kept = images.entries.keys().copied().collect::<Vec<_>>();
            kept.sort();
            assert_eq!(kept, vec![2, 3], "a view may still wait for 2");
            assert_eq!(images.retired.keys().copied().collect::<Vec<_>>(), vec![1]);
            assert_eq!(images.released_textures, 0);
            let revived = images.revive(1).unwrap();
            assert_eq!(revived.image.id, old_id);
            assert_eq!(revived.bytes, 32 * MEGABYTE);
            assert!(images.retired.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_revived_image_trims_older_entries_but_stays_itself(cx: &mut TestAppContext) {
        let now = Instant::now() + Duration::from_secs(600);
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            let entry = |age, bytes| Entry {
                pixels: decoded(1, 1),
                last_use: now - Duration::from_secs(age),
                bytes,
            };
            images.entries.insert(1, entry(300, 32 * MEGABYTE));
            images.entries.insert(2, entry(0, 10 * MEGABYTE));
            images.retired.insert(5, retired(32 * MEGABYTE));

            let handle = cx.entity();
            images.restore(5, now, &handle, cx);

            let mut kept = images.entries.keys().copied().collect::<Vec<_>>();
            kept.sort();
            assert_eq!(kept, vec![2, 5]);
            assert_eq!(images.retired.keys().copied().collect::<Vec<_>>(), vec![1]);
        });
    }

    #[gpui_kit::test]
    fn a_sweep_refreshes_first_and_drops_what_was_not_asked_for_again(cx: &mut TestAppContext) {
        cx.add_empty_window();
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            images.retired.insert(7, retired(5 * MEGABYTE));
            images.retired.insert(8, retired(3 * MEGABYTE));
            images.start_sweep(cx);
            assert!(images.retired.is_empty());
            assert_eq!(images.sweep.as_ref().unwrap().len(), 2);
            assert_eq!(images.released_textures, 0, "nothing goes before the delay");
            assert!(
                images.revive(8).is_some(),
                "an image drawn again comes back"
            );
            images.finish_sweep(cx);
            assert!(images.sweep.is_none());
            assert_eq!(images.released_textures, 1);
            assert_eq!(images.released_bytes, 5 * MEGABYTE);
        });
    }

    #[gpui_kit::test]
    fn images_over_budget_go_without_another_load(cx: &mut TestAppContext) {
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            let handle = cx.entity();
            for key in 1..=3 {
                images.entries.insert(
                    key,
                    Entry {
                        pixels: decoded(1, 1),
                        last_use: Instant::now(),
                        bytes: 40 * MEGABYTE,
                    },
                );
            }
            images.trim(Instant::now(), &handle, cx);
            images.schedule_trim(&handle, cx);
            assert_eq!(images.entries.len(), 3, "just shown");
        });

        cx.executor().advance_clock(KEEP_RECENT);
        cx.run_until_parked();
        images.update(cx, |images, _| {
            assert_eq!(images.entries.len(), 3, "still in use");
            for (key, entry) in &mut images.entries {
                entry.last_use = Instant::now() - KEEP_RECENT * 2 + Duration::from_millis(*key);
            }
        });

        cx.executor().advance_clock(KEEP_RECENT);
        cx.run_until_parked();
        images.update(cx, |images, _| {
            assert_eq!(images.entries.keys().copied().collect::<Vec<_>>(), vec![3]);
            assert!(!images.trim_scheduled, "the budget holds, so it ends");
        });
    }

    fn tick(cx: &mut TestAppContext) {
        cx.executor().advance_clock(KEEP_RECENT);
        cx.run_until_parked();
    }

    fn make_old(images: &mut BoundedImages, key: u64) {
        images.entries.get_mut(&key).unwrap().last_use = Instant::now() - KEEP_RECENT * 2;
    }

    #[gpui_kit::test]
    fn an_image_decoded_after_its_view_closed_goes_too(cx: &mut TestAppContext) {
        let path: Arc<Path> = Path::new("/no/such/picture.png").into();
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            for key in 1..=2 {
                let pixels = Pixels::Decoding {
                    waiting: Vec::new(),
                };
                let entry = Entry {
                    pixels,
                    last_use: Instant::now(),
                    bytes: 0,
                };
                images.entries.insert(key, entry);
                make_old(images, key);
            }
            let handle = cx.entity();
            cx.set_global(SharedImages(handle));
        });
        cx.update(trim_later);
        tick(cx);
        images.update(cx, |images, cx| {
            assert!(images.trim_scheduled, "still decoding");
            assert_eq!(images.entries.len(), 2);
            let large = RenderImage::new(vec![Frame::new(image::RgbaImage::new(4096, 4096))]);
            images.finish_preview(1, path.clone(), Some(large), cx);
            images.finish_preview(2, path, None, cx);
        });
        cx.run_until_parked();
        tick(cx);
        images.update(cx, |images, _| {
            assert!(
                !images.entries.contains_key(&1),
                "nobody asked for it again"
            );
            assert!(!images.trim_scheduled, "a failed decode is finished");
        });
    }

    #[gpui_kit::test]
    fn an_animation_over_budget_does_not_push_out_the_images_beside_it(cx: &mut TestAppContext) {
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            for (key, bytes) in [(1, 2 * BUDGET_BYTES), (2, MEGABYTE)] {
                let entry = Entry {
                    pixels: decoded(1, 1),
                    last_use: Instant::now(),
                    bytes,
                };
                images.entries.insert(key, entry);
            }
            make_old(images, 2);
            let handle = cx.entity();
            images.schedule_trim(&handle, cx);
        });
        for _ in 0..3 {
            tick(cx);
            images.update(cx, |images, _| {
                assert_eq!(images.entries.len(), 2);
                assert!(!images.sweep_scheduled && images.sweep.is_none());
            });
        }
        images.update(cx, |images, _| make_old(images, 1));
        tick(cx);
        images.update(cx, |images, _| {
            assert!(!images.entries.contains_key(&1), "it stopped playing");
            assert!(!images.trim_scheduled);
        });
    }

    struct Picture {
        path: Arc<Path>,
        renders: usize,
        without_pixels: usize,
    }

    impl gpui_kit::Render for Picture {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            self.renders += 1;
            if load(Request::Preview(&self.path), window, cx).is_none() {
                self.without_pixels += 1;
            }
            gpui_kit::div()
        }
    }

    #[gpui_kit::test]
    fn big_emoji_that_played_go_and_can_play_again(cx: &mut TestAppContext) {
        // 73 frames of 100 pixels, as the heart has.
        const FRAMES: u32 = 73;
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(100, 100 * FRAMES)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let strips: Vec<Arc<Strip>> = (0..30)
            .map(|index| {
                let source = crate::emoticons::StripSource {
                    url: format!("https://example.test/{index}.png").into(),
                    frame_duration: Duration::from_millis(41),
                };
                Arc::new(Strip::new(source, png.clone()).unwrap())
            })
            .collect();
        let (view, cx) = cx.add_window_view(|_, _| BigEmoji {
            playing: strips.clone(),
            decoded: 0,
        });
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert_eq!(view.decoded, strips.len(), "drawn again once decoded");
            view.playing.clear();
        });
        let images = cx.update(|_, cx| cx.global::<SharedImages>().0.clone());
        let kept = |images: &BoundedImages| images.bytes_used_since(None);
        images.update(cx, |images, _| {
            assert_eq!(kept(images), 30 * u64::from(FRAMES) * 40_000);
            for entry in images.entries.values_mut() {
                entry.last_use -= KEEP_RECENT * 2;
            }
        });

        for _ in 0..3 {
            cx.executor().advance_clock(KEEP_RECENT);
            cx.run_until_parked();
        }
        let gone = images.read_with(cx, |images, _| {
            assert!(kept(images) <= BUDGET_BYTES);
            assert!(images.released_textures > 0);
            strips
                .iter()
                .find(|each| !images.entries.contains_key(&hash(&each.source)))
                .cloned()
                .expect("one was freed")
        });

        view.update(cx, |view, cx| {
            view.playing = vec![gone];
            view.decoded = 0;
            cx.notify();
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.decoded, 1, "it plays again"));
    }

    struct BigEmoji {
        playing: Vec<Arc<Strip>>,
        decoded: usize,
    }

    impl gpui_kit::Render for BigEmoji {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            self.decoded = self
                .playing
                .iter()
                .filter(|each| strip(each, window, cx).is_some())
                .count();
            gpui_kit::div()
        }
    }

    #[gpui_kit::test]
    fn a_first_load_checks_the_budget_later(cx: &mut TestAppContext) {
        let path = Path::new("/no/such/picture.png").into();
        cx.add_window(|_, _| Picture {
            path,
            renders: 0,
            without_pixels: 0,
        });
        let scheduled = |cx: &mut TestAppContext| {
            cx.read(|cx| cx.global::<SharedImages>().0.read(cx).trim_scheduled)
        };
        assert!(scheduled(cx));
        cx.run_until_parked();
        tick(cx);
        assert!(
            !scheduled(cx),
            "it is not there, so nothing is left to check"
        );
    }

    #[gpui_kit::test]
    fn a_large_image_left_on_screen_stays_and_does_not_redraw_forever(cx: &mut TestAppContext) {
        let path: Arc<Path> = Path::new("/cache/images/large.png").into();
        let key = hash(&(&path, PREVIEW_EDGE));
        let images = cx.new(|_| BoundedImages::default());
        images.update(cx, |images, cx| {
            images.entries.insert(
                key,
                Entry {
                    pixels: decoded(4096, 4096),
                    last_use: Instant::now(),
                    bytes: 0,
                },
            );
            let handle = cx.entity();
            cx.set_global(SharedImages(handle));
        });
        let window = cx.add_window(|_, _| Picture {
            path,
            renders: 0,
            without_pixels: 0,
        });
        cx.run_until_parked();
        let scheduled =
            |cx: &mut TestAppContext| images.read_with(cx, |images, _| images.trim_scheduled);
        assert!(!scheduled(cx));
        cx.update(trim_later);
        assert!(scheduled(cx));

        let mut renders = Vec::new();
        for _ in 0..5 {
            // On screen without a repaint: old by its last use.
            images.update(cx, |images, _| {
                images.entries.get_mut(&key).unwrap().last_use = Instant::now() - KEEP_RECENT * 2;
            });
            cx.executor().advance_clock(KEEP_RECENT);
            cx.run_until_parked();
            cx.executor().advance_clock(SWEEP_DELAY);
            cx.run_until_parked();
            cx.executor().advance_clock(SWEEP_DELAY);
            cx.run_until_parked();
            renders.push(window.read_with(cx, |picture, _| picture.renders).unwrap());
        }
        assert_eq!(renders, vec![2; 5], "one refresh for the one trim");
        let without_pixels = window.read_with(cx, |picture, _| picture.without_pixels);
        assert_eq!(without_pixels.unwrap(), 0, "never decoded again");
        images.update(cx, |images, _| {
            assert!(images.entries.contains_key(&key));
            assert_eq!(images.released_textures, 0);
        });
        assert!(!scheduled(cx));
        cx.update(trim_later);
        assert!(scheduled(cx), "the view that showed it closed");
    }

    #[test]
    fn a_large_photo_is_decoded_scaled_down_and_an_animation_is_left_to_gpui() {
        let directory = tempfile::tempdir().unwrap();
        let photo = directory.path().join("photo");
        image::RgbaImage::new(3000, 2000)
            .save_with_format(&photo, ImageFormat::Png)
            .unwrap();
        let decoded = decode_preview(&photo).unwrap();
        assert_eq!(
            (decoded.size(0).width.0, decoded.size(0).height.0),
            (720, 480)
        );
        let animation = directory.path().join("animation");
        image::RgbaImage::new(10, 10)
            .save_with_format(&animation, ImageFormat::Gif)
            .unwrap();
        assert!(decode_preview(&animation).is_none());
    }

    #[gpui_kit::test]
    fn a_small_file_with_huge_dimensions_is_refused(cx: &mut TestAppContext) {
        let (side, header) = (20_000_u32.to_le_bytes(), 54_u32.to_le_bytes());
        let mut bitmap = b"BM\0\0\0\0\0\0\0\0".to_vec();
        bitmap.extend(header);
        bitmap.extend(40_u32.to_le_bytes());
        bitmap.extend(side);
        bitmap.extend(side);
        bitmap.extend([1, 0, 24, 0]);
        bitmap.extend([0; 24]);
        let picture = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Bmp, bitmap);
        let error = cx
            .update(|cx| picture.to_image_data(cx.svg_renderer()))
            .unwrap_err();
        assert!(error.to_string().contains("too large"), "{error:#}");
    }

    #[test]
    fn a_bounded_path_shares_the_entry_of_bounded() {
        let path = std::path::PathBuf::from("/cache/images/ab12.png");
        let ImageSource::Resource(shown) = ImageSource::from(path.clone()) else {
            panic!("a path is a resource");
        };
        assert_eq!(hash(&path_resource(&path)), hash(&shown));
    }
}

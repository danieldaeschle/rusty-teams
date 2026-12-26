use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calling::{VideoHub, VideoKey, VideoPicture};
use gpui_kit::*;
use image::{Frame, RgbaImage};

const STALE_AFTER: Duration = Duration::from_millis(2500);

struct Shown {
    image: Arc<RenderImage>,
    updated: Instant,
}

#[derive(Default)]
pub struct CallPictures {
    shown: HashMap<VideoKey, Shown>,
}

pub(crate) fn render_image(picture: VideoPicture) -> Option<Arc<RenderImage>> {
    let bytes = RgbaImage::from_raw(picture.width, picture.height, picture.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(bytes)])))
}

impl CallPictures {
    /// Takes the waiting pictures; false when there was none.
    pub fn apply(&mut self, hub: &VideoHub, cx: &mut App) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for (key, picture) in hub.drain() {
            let picture = Arc::try_unwrap(picture).unwrap_or_else(|shared| (*shared).clone());
            let Some(image) = render_image(picture) else {
                continue;
            };
            if let Some(previous) = self.shown.insert(
                key,
                Shown {
                    image,
                    updated: now,
                },
            ) {
                cx.drop_image(previous.image, None);
            }
            changed = true;
        }
        changed
    }

    pub fn live(&self, key: &VideoKey, now: Instant) -> Option<Arc<RenderImage>> {
        self.shown
            .get(key)
            .filter(|shown| {
                *key == VideoKey::Screen
                    || now.saturating_duration_since(shown.updated) < STALE_AFTER
            })
            .map(|shown| shown.image.clone())
    }

    /// True if any non-screen video transitioned past [`STALE_AFTER`] between `previous` and
    /// `now`, so callers can trigger a redraw to clear the stale frame without polling every tick.
    pub fn has_newly_stale(&self, previous: Instant, now: Instant) -> bool {
        self.shown.iter().any(|(key, shown)| {
            *key != VideoKey::Screen
                && previous.saturating_duration_since(shown.updated) < STALE_AFTER
                && now.saturating_duration_since(shown.updated) >= STALE_AFTER
        })
    }

    /// Pixels of the last picture, also when it is too old to show: a pause does not change the
    /// shape of a camera.
    pub fn size(&self, key: &VideoKey) -> Option<(u32, u32)> {
        let size = self.shown.get(key)?.image.size(0);
        Some((size.width.0 as u32, size.height.0 as u32))
    }

    pub fn forget(&mut self, key: &VideoKey, cx: &mut App) {
        if let Some(previous) = self.shown.remove(key) {
            cx.drop_image(previous.image, None);
        }
    }

    pub fn clear(&mut self, cx: &mut App) {
        for (_, previous) in self.shown.drain() {
            cx.drop_image(previous.image, None);
        }
    }
}

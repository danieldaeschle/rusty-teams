//! The pictures an earlier run downloaded, read from the account's picture folder before anyone can
//! download: offline, or while sign-in runs. Once the engine is up it keeps the same index, see
//! [`ImageFileCache::shared`], so what it downloads is found here too.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use futures_util::FutureExt as _;
use futures_util::future::Shared;
use gpui_kit::{App, Context, Task};
use store::ImageFileCache;
use store::account::Account;

use crate::app_state::{AppEvent, AppState};

/// One picture folder, read in the background on first need: its index reads the details of every saved
/// picture, too slow for drawing. Clones share the folder, its index and its read, as the orgs of one
/// account do. The default has nothing saved and reads no folder.
#[derive(Clone, Default)]
pub struct SavedPictures {
    folder: Option<Arc<Folder>>,
    reading: Rc<RefCell<Option<Shared<Task<()>>>>>,
}

struct Folder {
    path: PathBuf,
    /// Set by the first read that worked: a failed one leaves it for the next try.
    index: OnceLock<Arc<ImageFileCache>>,
    /// The background read ended, also when it failed, so nobody waits for it any more.
    read: AtomicBool,
}

impl SavedPictures {
    /// The pictures `account` downloaded.
    pub fn of(account: &Account) -> Self {
        crate::backend::image_directory(account)
            .map(Self::in_folder)
            .unwrap_or_default()
    }

    /// The pictures saved in `path`; the app names it through [`Self::of`].
    pub(crate) fn in_folder(path: PathBuf) -> Self {
        Self {
            folder: Some(Arc::new(Folder {
                path,
                index: OnceLock::new(),
                read: AtomicBool::new(false),
            })),
            reading: Rc::default(),
        }
    }

    /// Where the picture of `url` is saved. `None` until the folder is read, and for a picture not saved.
    pub fn path(&self, url: &str) -> Option<PathBuf> {
        self.folder.as_ref()?.index.get()?.path(url)
    }

    /// The read of the folder, started by the first caller: every caller waits for the same one. `None`
    /// once [`Self::path`] can answer, also when the folder could not be read, and when there is no
    /// folder (demo mode and tests).
    pub fn reading(&self, cx: &App) -> Option<Shared<Task<()>>> {
        let folder = self.folder.clone()?;
        if folder.index.get().is_some() || folder.read.load(Ordering::Acquire) {
            return None;
        }
        let mut reading = self.reading.borrow_mut();
        let read = reading.get_or_insert_with(|| {
            cx.background_executor()
                .spawn(async move {
                    if let Some(index) = folder.open() {
                        let _ = folder.index.set(index);
                    }
                    folder.read.store(true, Ordering::Release);
                })
                .shared()
        });
        Some(read.clone())
    }

    /// The folder's index for a download that cannot wait for [`Self::reading`]: reads the folder now
    /// if no read has worked yet, so a folder that could not be read is tried again. `None` without a
    /// folder, or when it cannot be read.
    pub(crate) fn index(&self) -> Option<Arc<ImageFileCache>> {
        let folder = self.folder.as_ref()?;
        if let Some(index) = folder.index.get() {
            return Some(index.clone());
        }
        let index = folder.open()?;
        Some(folder.index.get_or_init(|| index).clone())
    }
}

impl Folder {
    fn open(&self) -> Option<Arc<ImageFileCache>> {
        ImageFileCache::shared(&self.path, teams_core::IMAGE_CACHE_MAX_BYTES).ok()
    }
}

impl AppState {
    /// Nobody can download yet: draws what an earlier run saved. Anything else stays unasked, so the
    /// engine fetches it once it is up.
    pub(crate) fn saved_images(
        &mut self,
        urls: impl IntoIterator<Item = String>,
        cx: &mut Context<Self>,
    ) {
        let urls: Vec<String> = urls
            .into_iter()
            .filter(|url| self.directory.image(url).is_none())
            .collect();
        if urls.is_empty() {
            return;
        }
        if let Some(reading) = self.saved_pictures.reading(cx) {
            let first = self.waiting_for_saved_pictures.is_empty();
            self.waiting_for_saved_pictures.extend(urls);
            if first {
                cx.spawn(async move |this, cx| {
                    reading.await;
                    this.update(cx, |state, cx| {
                        let waiting = std::mem::take(&mut state.waiting_for_saved_pictures);
                        state.saved_images(waiting, cx);
                    })
                    .ok();
                })
                .detach();
            }
            return;
        }
        let found: Vec<String> = urls
            .into_iter()
            .filter_map(|url| {
                let path = self.saved_pictures.path(&url)?;
                self.directory.set_image(&url, &path);
                Some(url)
            })
            .collect();
        if !found.is_empty() {
            cx.emit(AppEvent::Images(found));
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use store::ImageFileCache;

    use super::SavedPictures;

    const URL: &str = "https://example.test/emoji/party.png";

    /// A folder where an earlier run saved the picture of [`URL`].
    fn folder_with_a_picture() -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        ImageFileCache::open(folder.path(), u64::MAX)
            .unwrap()
            .put(URL, b"png", "png")
            .unwrap();
        folder
    }

    #[gpui_kit::test]
    fn a_saved_picture_is_found_once_the_folder_is_read(cx: &mut TestAppContext) {
        let folder = folder_with_a_picture();
        let saved = SavedPictures::in_folder(folder.path().to_owned());
        assert_eq!(saved.path(URL), None, "not before it is read");
        assert!(cx.update(|cx| saved.reading(cx)).is_some());
        cx.run_until_parked();
        assert!(cx.update(|cx| saved.reading(cx)).is_none(), "read once");
        let path = saved.path(URL).expect("the saved picture");
        assert!(path.starts_with(folder.path()));
        assert_eq!(saved.path("https://example.test/emoji/other.png"), None);
    }

    #[gpui_kit::test]
    fn clones_wait_for_the_same_read(cx: &mut TestAppContext) {
        let folder = folder_with_a_picture();
        let saved = SavedPictures::in_folder(folder.path().to_owned());
        let other_org = saved.clone();
        let first = cx.update(|cx| saved.reading(cx)).unwrap();
        let second = cx
            .update(|cx| other_org.reading(cx))
            .expect("a clone waits too");
        assert!(first.ptr_eq(&second), "one read, not two");
        cx.run_until_parked();
        assert!(
            other_org.path(URL).is_some(),
            "the clone reads the same index"
        );
    }

    #[gpui_kit::test]
    fn a_picture_the_engine_saves_later_is_found_too(cx: &mut TestAppContext) {
        let folder = folder_with_a_picture();
        let saved = SavedPictures::in_folder(folder.path().to_owned());
        assert!(cx.update(|cx| saved.reading(cx)).is_some());
        cx.run_until_parked();
        let later = "https://example.test/emoji/later.png";
        // The engine of the same account, which keeps the folder's one index.
        let engine = ImageFileCache::shared(folder.path(), u64::MAX).unwrap();
        let path = engine.put(later, b"png", "png").unwrap();
        assert_eq!(saved.path(later), Some(path));
    }

    #[gpui_kit::test]
    fn the_index_can_be_had_at_once_and_is_then_read(cx: &mut TestAppContext) {
        let folder = folder_with_a_picture();
        let saved = SavedPictures::in_folder(folder.path().to_owned());
        let index = saved.index().expect("the folder's index");
        assert!(index.path(URL).is_some());
        assert!(
            cx.update(|cx| saved.reading(cx)).is_none(),
            "no second read"
        );
        assert!(saved.path(URL).is_some());
    }

    #[gpui_kit::test]
    fn a_folder_that_could_not_be_read_is_read_on_the_next_try(cx: &mut TestAppContext) {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("images");
        // A file where the folder should be: it cannot be read as one.
        std::fs::write(&path, b"not a folder").unwrap();
        let saved = SavedPictures::in_folder(path.clone());
        assert!(cx.update(|cx| saved.reading(cx)).is_some());
        cx.run_until_parked();
        assert!(saved.index().is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(saved.index().is_some(), "tried again");
        assert!(cx.update(|cx| saved.reading(cx)).is_none());
    }

    #[gpui_kit::test]
    fn by_default_there_is_no_index(cx: &mut TestAppContext) {
        let _ = cx;
        assert!(SavedPictures::default().index().is_none());
    }

    #[gpui_kit::test]
    fn by_default_nothing_is_saved_and_no_folder_is_read(cx: &mut TestAppContext) {
        let saved = SavedPictures::default();
        assert!(cx.update(|cx| saved.reading(cx)).is_none());
        assert_eq!(saved.path(URL), None);
    }
}

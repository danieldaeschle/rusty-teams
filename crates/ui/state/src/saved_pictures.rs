//! The pictures an earlier run downloaded, read from the account's picture folder before anyone can
//! download: offline, or while sign-in runs. The engine opens the same folder for itself once it is up.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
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
    index: OnceLock<Option<ImageFileCache>>,
}

impl SavedPictures {
    /// The pictures `account` downloaded.
    pub fn of(account: &Account) -> Self {
        crate::backend::image_directory(account)
            .map(Self::in_folder)
            .unwrap_or_default()
    }

    pub fn in_folder(path: PathBuf) -> Self {
        Self {
            folder: Some(Arc::new(Folder {
                path,
                index: OnceLock::new(),
            })),
            reading: Rc::default(),
        }
    }

    /// Where the picture of `url` is saved. `None` until the folder is read, and for a picture not saved.
    pub fn path(&self, url: &str) -> Option<PathBuf> {
        self.folder.as_ref()?.index.get()?.as_ref()?.path(url)
    }

    /// The read of the folder, started by the first caller: every caller waits for the same one. `None`
    /// once [`Self::path`] can answer: the folder was read, also when it could not be, or nothing is saved.
    pub fn reading(&self, cx: &App) -> Option<Shared<Task<()>>> {
        let folder = self.folder.clone()?;
        if folder.index.get().is_some() {
            return None;
        }
        let mut reading = self.reading.borrow_mut();
        let read = reading.get_or_insert_with(|| {
            cx.background_executor()
                .spawn(async move {
                    let index =
                        ImageFileCache::open(&folder.path, crate::backend::IMAGE_CACHE_MAX_BYTES)
                            .ok();
                    let _ = folder.index.set(index);
                })
                .shared()
        });
        Some(read.clone())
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
    fn by_default_nothing_is_saved_and_no_folder_is_read(cx: &mut TestAppContext) {
        let saved = SavedPictures::default();
        assert!(cx.update(|cx| saved.reading(cx)).is_none());
        assert_eq!(saved.path(URL), None);
    }
}

//! The pickers' Teams stills, taken from [`Directory`](crate::data::Directory): the same disk copy as the
//! emoji in messages, downloaded once by the engine, personal or demo path.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use app_ui_kit::emoticons::{Still, StillSource, set_still_source};
use gpui_kit::{App, Entity, EntityId, Subscription, WeakEntity};
use teams_core::ImageRef;

use crate::app_state::{AppEvent, AppState};

/// Makes the emoji pictures of the pickers, reactions and quick bar come from `app`'s picture cache.
pub fn install_still_source(app: &Entity<AppState>, cx: &mut App) {
    let account = app.read(cx).account.clone();
    let folder = Arc::new(OnceLock::<Option<store::ImageFileCache>>::new());
    let read = folder.clone();
    let on_disk: OnDisk = Box::new(move |url| read.get()?.as_ref()?.path(url));
    let mut stills = DirectoryStills::new(app, on_disk, cx);
    // On first use, and never while drawing: the index needs the details of every saved picture.
    stills.open_folder = Some(Box::new(move |waiting, cx| {
        let opened = cx.background_executor().spawn(async move {
            let directory = crate::backend::image_directory(&account);
            let cache = directory.and_then(|directory| {
                store::ImageFileCache::open(&directory, crate::backend::IMAGE_CACHE_MAX_BYTES).ok()
            });
            let _ = folder.set(cache);
        });
        cx.spawn(async move |cx| {
            opened.await;
            cx.update(|cx| wake_all(&waiting, cx));
        })
        .detach();
    }));
    set_still_source(stills, cx);
}

/// Where the account keeps a downloaded picture on disk, by URL.
type OnDisk = Box<dyn Fn(&str) -> Option<std::path::PathBuf>>;

/// Opens the folder in the background and wakes the waiting views when it can be read.
type OpenFolder = Box<dyn FnOnce(Waiting, &mut App)>;

/// The views waiting for each still, by URL. A URL in it has been asked for, or was drawn before sign-in.
type Waiting = Rc<RefCell<HashMap<String, Vec<EntityId>>>>;

struct DirectoryStills {
    app: WeakEntity<AppState>,
    waiting: Waiting,
    on_disk: OnDisk,
    open_folder: Option<OpenFolder>,
    _images: Subscription,
}

impl DirectoryStills {
    fn new(app: &Entity<AppState>, on_disk: OnDisk, cx: &mut App) -> Self {
        let waiting = Waiting::default();
        let woken = waiting.clone();
        let images = cx.subscribe(app, move |app, event: &AppEvent, cx| match event {
            AppEvent::Images(keys) => {
                for key in keys {
                    wake(&woken, key, cx);
                }
            }
            AppEvent::EngineReady => settle(&app, &woken, true, cx),
            // A personal session tells of itself with `Directory`.
            AppEvent::Refresh | AppEvent::Directory => settle(&app, &woken, false, cx),
            _ => {}
        });
        Self {
            app: app.downgrade(),
            waiting,
            on_disk,
            open_folder: None,
            _images: images,
        }
    }
}

impl DirectoryStills {
    /// Nobody can download yet (offline, or sign-in still running): a picture saved by an earlier run is
    /// drawn from disk, any other falls back. Its view is drawn again once the engine is up, to ask for it.
    fn before_sign_in(&mut self, url: &str, view: EntityId, cx: &mut App) -> Still {
        if let Some(path) = (self.on_disk)(url) {
            let (app, url, found) = (self.app.clone(), url.to_owned(), path.clone());
            cx.defer(move |cx| {
                if let Some(app) = app.upgrade() {
                    app.update(cx, |state, _| state.directory.set_image(&url, &found));
                }
            });
            return Still::Ready(path);
        }
        let mut waiting = self.waiting.borrow_mut();
        let views = waiting.entry(url.to_owned()).or_default();
        if !views.contains(&view) {
            views.push(view);
        }
        drop(waiting);
        if let Some(open_folder) = self.open_folder.take() {
            let waiting = self.waiting.clone();
            cx.defer(move |cx| open_folder(waiting, cx));
        }
        Still::Unavailable
    }
}

impl StillSource for DirectoryStills {
    fn still(&mut self, url: &str, view: EntityId, cx: &mut App) -> Still {
        let Some(app) = self.app.upgrade() else {
            return Still::Unavailable;
        };
        let state = app.read(cx);
        let directory = &state.directory;
        if let Some(entry) = directory.image(url) {
            return Still::Ready(entry.path.clone());
        }
        if directory.image_in_cooldown(url) {
            return Still::Unavailable;
        }
        if !state.can_request_images() {
            return self.before_sign_in(url, view, cx);
        }
        let mut waiting = self.waiting.borrow_mut();
        let first = !waiting.contains_key(url);
        let views = waiting.entry(url.to_owned()).or_default();
        if !views.contains(&view) {
            views.push(view);
        }
        drop(waiting);
        if first {
            let (app, url, waiting) = (self.app.clone(), url.to_owned(), self.waiting.clone());
            // Painting must not update the app state.
            cx.defer(move |cx| ask(&app, &url, &waiting, cx));
        }
        Still::Pending
    }
}

fn ask(app: &WeakEntity<AppState>, url: &str, waiting: &Waiting, cx: &mut App) {
    let Some(app) = app.upgrade() else {
        wake(waiting, url, cx);
        return;
    };
    let image = ImageRef {
        id: url.to_owned(),
        url: url.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    app.update(cx, |state, cx| state.request_images(vec![image], cx));
    // A request can settle at once without telling anyone: the demo refuses downloads that way.
    let directory = &app.read(cx).directory;
    if directory.image(url).is_some() || directory.image_in_cooldown(url) {
        wake(waiting, url, cx);
    }
}

/// Some answers come without the picture's key: a prefetch that failed only refreshes, and a still drawn
/// before sign-in was never asked for. Redraws the views of every still settled since, or not asked for
/// while someone can now take the request, so they draw it, fall back, or ask.
fn settle(app: &Entity<AppState>, waiting: &Waiting, engine_ready: bool, cx: &mut App) {
    let state = app.read(cx);
    let directory = &state.directory;
    let can_ask = engine_ready || state.can_request_images();
    let settled: Vec<String> = waiting
        .borrow()
        .keys()
        .filter(|url| {
            directory.image(url).is_some()
                || directory.image_in_cooldown(url)
                || (can_ask && !directory.images_requested.contains(*url))
        })
        .cloned()
        .collect();
    for url in settled {
        wake(waiting, &url, cx);
    }
}

fn wake_all(waiting: &Waiting, cx: &mut App) {
    let urls: Vec<String> = waiting.borrow().keys().cloned().collect();
    for url in urls {
        wake(waiting, &url, cx);
    }
}

/// Redraws the views that drew `url` before it arrived, or before it failed.
fn wake(waiting: &Waiting, url: &str, cx: &mut App) {
    let views = waiting.borrow_mut().remove(url);
    for view in views.into_iter().flatten() {
        cx.notify(view);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Arc;

    use app_ui_kit::emoticons::{Still, StillSource as _};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::{DirectoryStills, OnDisk};
    use crate::app_state::{AppEvent, AppState, Mode};

    fn state(mode: Mode, cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.new(|_| AppState::new(store, mode))
    }

    /// The demo downloads with nobody signed in. Tests leave `demo_downloads` off, so it never touches the
    /// network and refuses every Teams still at once.
    fn demo(cx: &mut TestAppContext) -> Entity<AppState> {
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        state(mode, cx)
    }

    /// A signed-in account before its engine is up: nobody can download yet.
    fn before_the_engine(cx: &mut TestAppContext) -> Entity<AppState> {
        state(Mode::default(), cx)
    }

    /// The account's picture folder, holding `saved` (URL and file).
    fn folder(saved: Option<(String, PathBuf)>) -> OnDisk {
        Box::new(move |url| {
            saved
                .as_ref()
                .filter(|(key, _)| key == url)
                .map(|(_, path)| path.clone())
        })
    }

    fn stills(app: &Entity<AppState>, cx: &mut TestAppContext) -> DirectoryStills {
        cx.update(|cx| DirectoryStills::new(app, folder(None), cx))
    }

    fn teams_still(name: &str) -> String {
        format!(
            "{}/{name}/default/50_f.png",
            chatsvc::teams_cdn::EMOTICON_BASE_URL
        )
    }

    /// A view, and how often it was redrawn. Keep the view: a dropped one is never redrawn.
    fn probe(cx: &mut TestAppContext) -> (Entity<()>, Rc<Cell<usize>>) {
        let view = cx.new(|_| ());
        let redraws = Rc::new(Cell::new(0));
        let counted = redraws.clone();
        cx.update(|cx| {
            cx.observe(&view, move |_, _| counted.set(counted.get() + 1))
                .detach()
        });
        (view, redraws)
    }

    #[gpui_kit::test]
    fn a_cached_still_is_ready(cx: &mut TestAppContext) {
        let app = demo(cx);
        let url = teams_still("smile");
        let path = PathBuf::from("/cache/images/smile.png");
        app.update(cx, |state, _| state.directory.set_image(&url, &path));
        let (view, _) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| {
            assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Ready(path));
        });
    }

    #[gpui_kit::test]
    fn two_views_wait_for_one_still(cx: &mut TestAppContext) {
        let app = demo(cx);
        let url = teams_still("heart");
        let (first, first_redraws) = probe(cx);
        let (second, second_redraws) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| {
            assert_eq!(stills.still(&url, first.entity_id(), cx), Still::Pending);
            assert_eq!(stills.still(&url, second.entity_id(), cx), Still::Pending);
            assert_eq!(stills.still(&url, first.entity_id(), cx), Still::Pending);
            // Before the deferred request runs: one entry, so asked for once, each view listed once.
            assert_eq!(
                stills.waiting.borrow().get(&url),
                Some(&vec![first.entity_id(), second.entity_id()])
            );
        });
        cx.run_until_parked();
        assert_eq!((first_redraws.get(), second_redraws.get()), (1, 1));
    }

    #[gpui_kit::test]
    fn a_refused_request_lets_the_waiting_view_fall_back(cx: &mut TestAppContext) {
        let app = demo(cx);
        let url = teams_still("laugh");
        let (view, redraws) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Pending));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Unavailable));
    }

    #[gpui_kit::test]
    fn an_arriving_still_redraws_the_waiting_view(cx: &mut TestAppContext) {
        let app = demo(cx);
        // Not a Teams still: the demo leaves it alone, so it stays on its way.
        let (arriving, other) = ("https://example.test/a.png", "https://example.test/b.png");
        let (view, redraws) = probe(cx);
        let (other_view, other_redraws) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| {
            assert_eq!(stills.still(arriving, view.entity_id(), cx), Still::Pending);
            assert_eq!(
                stills.still(other, other_view.entity_id(), cx),
                Still::Pending
            );
        });
        cx.run_until_parked();
        assert_eq!((redraws.get(), other_redraws.get()), (0, 0));
        app.update(cx, |_, cx| {
            cx.emit(AppEvent::Images(vec![arriving.to_owned()]))
        });
        cx.run_until_parked();
        assert_eq!((redraws.get(), other_redraws.get()), (1, 0));
    }

    #[gpui_kit::test]
    fn a_dropped_app_gives_no_still(cx: &mut TestAppContext) {
        let app = demo(cx);
        let (view, _) = probe(cx);
        let mut stills = stills(&app, cx);
        drop(app);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                stills.still(&teams_still("sad"), view.entity_id(), cx),
                Still::Unavailable
            )
        });
    }

    #[gpui_kit::test]
    fn before_the_engine_a_saved_still_is_drawn_from_disk(cx: &mut TestAppContext) {
        let app = before_the_engine(cx);
        let url = teams_still("like");
        let path = PathBuf::from("/data/images/like.png");
        let (view, _) = probe(cx);
        let mut stills = cx
            .update(|cx| DirectoryStills::new(&app, folder(Some((url.clone(), path.clone()))), cx));
        cx.update(|cx| {
            assert_eq!(
                stills.still(&url, view.entity_id(), cx),
                Still::Ready(path.clone())
            )
        });
        cx.run_until_parked();
        let learned = app.read_with(cx, |state, _| {
            state.directory.image(&url).map(|entry| entry.path.clone())
        });
        assert_eq!(
            learned,
            Some(path),
            "the cache learns it, so it is not looked up again"
        );
    }

    #[gpui_kit::test]
    fn before_the_engine_a_missing_still_falls_back_until_the_engine_is_ready(
        cx: &mut TestAppContext,
    ) {
        let app = before_the_engine(cx);
        let url = teams_still("like");
        let (view, redraws) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Unavailable));
        cx.run_until_parked();
        app.update(cx, |state, cx| state.changed(cx));
        cx.run_until_parked();
        assert_eq!(
            redraws.get(),
            0,
            "a refresh before the engine changes nothing for it"
        );
        app.update(cx, |_, cx| cx.emit(AppEvent::EngineReady));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1, "drawn again, to ask the engine");
    }

    #[gpui_kit::test]
    fn the_saved_pictures_are_opened_once_and_then_drawn(cx: &mut TestAppContext) {
        let app = before_the_engine(cx);
        let url = teams_still("like");
        let path = PathBuf::from("/data/images/like.png");
        let is_open = Rc::new(Cell::new(false));
        let (view, redraws) = probe(cx);
        let mut stills = cx.update(|cx| {
            let (read, saved) = (is_open.clone(), path.clone());
            let on_disk: OnDisk = Box::new(move |_| read.get().then(|| saved.clone()));
            DirectoryStills::new(&app, on_disk, cx)
        });
        let opens = Rc::new(Cell::new(0));
        let (opened, count) = (is_open.clone(), opens.clone());
        stills.open_folder = Some(Box::new(move |waiting, cx| {
            opened.set(true);
            count.set(count.get() + 1);
            super::wake_all(&waiting, cx);
        }));
        let mut draw = |cx: &mut TestAppContext| {
            let drawn = cx.update(|cx| stills.still(&url, view.entity_id(), cx));
            cx.run_until_parked();
            drawn
        };
        assert_eq!(draw(cx), Still::Unavailable, "drawing does not wait for it");
        assert_eq!((opens.get(), redraws.get()), (1, 1));
        assert_eq!(draw(cx), Still::Ready(path));
        assert_eq!(opens.get(), 1);
    }

    #[gpui_kit::test]
    fn a_personal_session_lets_a_still_drawn_before_it_be_asked_for(cx: &mut TestAppContext) {
        let app = before_the_engine(cx);
        let url = teams_still("like");
        let (view, redraws) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Unavailable));
        app.update(cx, |state, cx| {
            // Stands for the session: something can take the request now.
            state.mode.demo = true;
            cx.emit(AppEvent::Directory)
        });
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Pending));
    }

    #[gpui_kit::test]
    fn a_still_that_failed_elsewhere_lets_the_waiting_view_fall_back(cx: &mut TestAppContext) {
        let app = demo(cx);
        let url = teams_still("clap");
        // A prefetch of the same picture is on its way, so this request joins it.
        app.update(cx, |state, _| {
            state.directory.images_requested.insert(url.clone());
        });
        let (view, redraws) = probe(cx);
        let mut stills = stills(&app, cx);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Pending));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 0);
        // The prefetch failed: it says so with a refresh, not with the picture's key.
        app.update(cx, |state, cx| {
            state.directory.mark_image_failed(&url);
            state.changed(cx);
        });
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Unavailable));
    }
}

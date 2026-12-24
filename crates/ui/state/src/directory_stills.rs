//! The pickers' Teams stills, taken from [`Directory`](crate::data::Directory): one disk copy for every
//! view that shows an emoji, and the engine, personal or demo path that downloads it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use app_ui_kit::emoticons::{Still, StillSource, set_still_source};
use gpui_kit::{App, Entity, EntityId, Subscription, WeakEntity};
use teams_core::ImageRef;

use crate::app_state::{AppEvent, AppState};

/// Makes the emoji pictures of the pickers, reactions and quick bar come from `app`'s picture cache.
pub fn install_still_source(app: &Entity<AppState>, cx: &mut App) {
    let stills = DirectoryStills::new(app, cx);
    set_still_source(stills, cx);
}

/// The views waiting for each still, by URL. A URL in it has been asked for.
type Waiting = Rc<RefCell<HashMap<String, Vec<EntityId>>>>;

struct DirectoryStills {
    app: WeakEntity<AppState>,
    waiting: Waiting,
    _images: Subscription,
}

impl DirectoryStills {
    fn new(app: &Entity<AppState>, cx: &mut App) -> Self {
        let waiting = Waiting::default();
        let woken = waiting.clone();
        let images = cx.subscribe(app, move |app, event: &AppEvent, cx| match event {
            AppEvent::Images(keys) => {
                for key in keys {
                    wake(&woken, key, cx);
                }
            }
            AppEvent::EngineReady | AppEvent::Refresh => settle(&app, &woken, cx),
            _ => {}
        });
        Self {
            app: app.downgrade(),
            waiting,
            _images: images,
        }
    }
}

impl StillSource for DirectoryStills {
    fn still(&mut self, url: &str, view: EntityId, cx: &mut App) -> Still {
        let Some(app) = self.app.upgrade() else {
            return Still::Unavailable;
        };
        let directory = &app.read(cx).directory;
        if let Some(entry) = directory.image(url) {
            return Still::Ready(entry.path.clone());
        }
        if directory.image_in_cooldown(url) {
            return Still::Unavailable;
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

/// Some answers come without the picture's key: a prefetch that failed only refreshes, and a request made
/// before the engine was up was dropped. Redraws the views of every still settled since, or never taken,
/// so they draw it, fall back, or ask again.
fn settle(app: &Entity<AppState>, waiting: &Waiting, cx: &mut App) {
    let directory = &app.read(cx).directory;
    let settled: Vec<String> = waiting
        .borrow()
        .keys()
        .filter(|url| {
            directory.image(url).is_some()
                || directory.image_in_cooldown(url)
                || !directory.images_requested.contains(*url)
        })
        .cloned()
        .collect();
    for url in settled {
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

    use super::DirectoryStills;
    use crate::app_state::{AppEvent, AppState, Mode};

    /// The demo leaves `demo_downloads` off: it never touches the network, and a Teams still it is
    /// asked for fails at once.
    fn demo(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        cx.new(|_| AppState::new(store, mode))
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
        cx.update(|cx| {
            let mut stills = DirectoryStills::new(&app, cx);
            assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Ready(path));
        });
    }

    #[gpui_kit::test]
    fn two_views_wait_for_one_still(cx: &mut TestAppContext) {
        let app = demo(cx);
        let url = teams_still("heart");
        let (first, first_redraws) = probe(cx);
        let (second, second_redraws) = probe(cx);
        let mut stills = cx.update(|cx| DirectoryStills::new(&app, cx));
        cx.update(|cx| {
            assert_eq!(stills.still(&url, first.entity_id(), cx), Still::Pending);
            assert_eq!(stills.still(&url, second.entity_id(), cx), Still::Pending);
            assert_eq!(stills.still(&url, first.entity_id(), cx), Still::Pending);
        });
        cx.run_until_parked();
        assert_eq!((first_redraws.get(), second_redraws.get()), (1, 1));
    }

    #[gpui_kit::test]
    fn a_refused_request_lets_the_waiting_view_fall_back(cx: &mut TestAppContext) {
        let app = demo(cx);
        let url = teams_still("laugh");
        let (view, redraws) = probe(cx);
        let mut stills = cx.update(|cx| DirectoryStills::new(&app, cx));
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
        let mut stills = cx.update(|cx| DirectoryStills::new(&app, cx));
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
        let mut stills = cx.update(|cx| DirectoryStills::new(&app, cx));
        drop(app);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                stills.still(&teams_still("sad"), view.entity_id(), cx),
                Still::Unavailable
            )
        });
    }

    /// A signed-in account before its engine is up: nothing downloads yet.
    fn before_the_engine(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.new(|_| AppState::new(store, Mode::default()))
    }

    #[gpui_kit::test]
    fn a_still_asked_for_before_the_engine_is_asked_for_again_when_it_is_ready(
        cx: &mut TestAppContext,
    ) {
        let app = before_the_engine(cx);
        let url = teams_still("like");
        let (view, redraws) = probe(cx);
        let mut stills = cx.update(|cx| DirectoryStills::new(&app, cx));
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Pending));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 0, "nobody took the request yet");
        app.update(cx, |_, cx| cx.emit(AppEvent::EngineReady));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1);
    }

    #[gpui_kit::test]
    fn a_still_that_failed_elsewhere_lets_the_waiting_view_fall_back(cx: &mut TestAppContext) {
        let app = before_the_engine(cx);
        let url = teams_still("clap");
        let (view, redraws) = probe(cx);
        let mut stills = cx.update(|cx| DirectoryStills::new(&app, cx));
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Pending));
        cx.run_until_parked();
        // A prefetch of the same picture failed: it says so with a refresh, not with the picture's key.
        app.update(cx, |state, cx| {
            state.directory.mark_image_failed(&url);
            state.changed(cx);
        });
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1);
        cx.update(|cx| assert_eq!(stills.still(&url, view.entity_id(), cx), Still::Unavailable));
    }
}

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use crate::channel_files::DownloadSource;
use app_base::downloads::{self, DownloadKey, PartFile, Replacement};
use app_base::ui_locale::tr;
use gpui_kit::Context;
use teams_core::FileCard;
use tokio::sync::mpsc::UnboundedSender;

use crate::app_state::{AppEvent, AppState, selection_for, selection_title};
use crate::backend::Engine;
use crate::notice::short_error;
use crate::runtime;

const DOWNLOADS_TITLE_LINGER: Duration = Duration::from_secs(10);
const DOWNLOADS_PEEK_TIME: Duration = Duration::from_secs(3);

const DOWNLOADS_META_KEY: &str = "downloads_history";
const DEMO_DOWNLOAD_STEPS: u8 = 10;
const DEMO_DOWNLOAD_STEP: Duration = Duration::from_millis(100);

const BULK_DOWNLOAD_CONCURRENCY: usize = 3;
static BULK_DOWNLOAD_PERMITS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();

async fn bulk_download_permit(bulk: bool) -> Option<tokio::sync::OwnedSemaphorePermit> {
    if !bulk {
        return None;
    }
    Some(
        BULK_DOWNLOAD_PERMITS
            .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(BULK_DOWNLOAD_CONCURRENCY)))
            .clone()
            .acquire_owned()
            .await
            .expect("private bulk download semaphore is never closed"),
    )
}

/// What a file download was started from, so it can run again after a failure.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub card: FileCard,
    pub source: DownloadSource,
    bulk_retry: Option<BulkRetry>,
}

#[derive(Debug, Clone)]
struct BulkRetry {
    target: PathBuf,
    engine: Option<Weak<Engine>>,
    demo: bool,
}

impl BulkRetry {
    fn same_session(&self, demo: bool, engine: Option<&Arc<Engine>>) -> bool {
        if self.demo {
            return demo;
        }
        !demo
            && self
                .engine
                .as_ref()
                .and_then(Weak::upgrade)
                .zip(engine)
                .is_some_and(|(previous, current)| Arc::ptr_eq(&previous, current))
    }
}

enum DownloadEvent {
    Progress(u8),
    Finished(Result<PathBuf, String>),
}

enum DownloadBackend {
    Work(std::sync::Arc<Engine>),
    Personal(session::Session),
}

async fn save_file(
    engine: &Engine,
    card: &FileCard,
    target: &Path,
    source: &DownloadSource,
    replacement: Option<Replacement>,
    bulk: bool,
    events: &UnboundedSender<DownloadEvent>,
) -> Result<PathBuf, String> {
    let mut part = PartFile::create_at(target, replacement).map_err(|error| short_error(&error))?;
    let write = |bytes: &[u8]| part.write(bytes);
    let progress = |percent| {
        let _ = events.send(DownloadEvent::Progress(percent));
    };
    match source {
        DownloadSource::Share => engine.download_file(&card.open_url, write, progress).await,
        DownloadSource::Library(file) => engine.download_library_file(file, write, progress).await,
    }
    .map_err(|error| short_error(&error))?;
    let saved = if bulk {
        part.finish_bulk_from(Some(&card.open_url))
    } else {
        part.finish_from(Some(&card.open_url))
    };
    saved.map_err(|error| short_error(&error))
}

async fn save_personal_file(
    session: &session::Session,
    card: &FileCard,
    target: &Path,
    source: &DownloadSource,
    replacement: Option<Replacement>,
    events: &UnboundedSender<DownloadEvent>,
) -> Result<PathBuf, String> {
    if !matches!(source, DownloadSource::Share) {
        return Err(tr("notice.personal_library_download_unavailable"));
    }
    if chatsvc::personal::personal_file_url(&card.open_url).is_none() {
        return Err(tr("notice.personal_link_download_unavailable"));
    }
    let mut part = PartFile::create_at(target, replacement).map_err(|error| short_error(&error))?;
    let _ = events.send(DownloadEvent::Progress(0));
    let bytes = chatsvc::personal::download_file(session, &card.open_url)
        .await
        .map_err(|error| short_error(&error))?;
    part.write(&bytes).map_err(|error| short_error(&error))?;
    let saved = part
        .finish_from(Some(&card.open_url))
        .map_err(|error| short_error(&error))?;
    let _ = events.send(DownloadEvent::Progress(100));
    Ok(saved)
}

/// Loads saved downloads and reports whether the stored history could be read safely. When the
/// read fails or the snapshot is unreadable, callers must not overwrite it with a partial history.
pub(crate) fn load_saved_downloads(store: &store::Store) -> (downloads::Downloads, bool) {
    let stored = match store.meta(DOWNLOADS_META_KEY) {
        Ok(stored) => stored,
        Err(error) => {
            log::warn!("reading {DOWNLOADS_META_KEY} failed: {error}");
            return (downloads::Downloads::default(), false);
        }
    };
    let Some(json) = stored else {
        return (downloads::Downloads::default(), true);
    };
    let entries = match serde_json::from_str::<Vec<downloads::DownloadEntry>>(&json) {
        Ok(entries) => entries,
        Err(error) => {
            log::warn!("parsing {DOWNLOADS_META_KEY} failed: {error}");
            return (downloads::Downloads::default(), false);
        }
    };
    let mut saved = downloads::Downloads::default();
    saved.restore_saved(entries);
    (saved, true)
}

impl AppState {
    pub fn download_request(&self, key: &DownloadKey) -> Option<DownloadRequest> {
        let mut request = self.download_requests.get(key)?.clone();
        if let DownloadSource::Library(file) = &mut request.source {
            file.cached_url = None;
        }
        Some(request)
    }

    pub fn start_download(
        &mut self,
        key: DownloadKey,
        card: FileCard,
        source: DownloadSource,
        target: PathBuf,
        replace: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        // A caller has already chosen this destination. Retry actions must
        // use retry_bulk_download before opening a picker, not intercept an
        // independently confirmed save after the picker returns.
        self.start_download_inner(key, card, source, target, replace, false, cx)
    }

    /// Retry a failed batch item in its original directory under the same
    /// no-replace and concurrency policy. None means it was not a bulk retry.
    pub fn retry_bulk_download(
        &mut self,
        key: &DownloadKey,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if !matches!(
            self.downloads.state(key),
            Some(downloads::DownloadState::Failed(_))
        ) {
            return None;
        }
        let request = self.download_request(key)?;
        let retry = request.bulk_retry?;
        if !retry.same_session(self.mode.demo, self.engine.as_ref()) {
            self.raise_notice(tr("shared_tab.bulk_retry_session"), None, cx);
            return Some(false);
        }
        Some(self.start_bulk_download(key.clone(), request.card, request.source, retry.target, cx))
    }

    /// The batch chooses its directory once and never requests replacement.
    pub fn start_bulk_download(
        &mut self,
        key: DownloadKey,
        card: FileCard,
        source: DownloadSource,
        target: PathBuf,
        cx: &mut Context<Self>,
    ) -> bool {
        if !downloads::bulk_download_should_start(self.downloads.state(&key)) {
            return false;
        }
        self.start_download_inner(key, card, source, target, false, true, cx)
    }

    fn start_download_inner(
        &mut self,
        key: DownloadKey,
        card: FileCard,
        source: DownloadSource,
        target: PathBuf,
        replace: bool,
        bulk: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let source_title = selection_for(&self.sidebar, &key.conversation_id)
            .map(|selection| selection_title(&self.sidebar, &selection))
            .unwrap_or_else(|| tr("common.chat"));
        if !self.downloads.begin(&key, &card.name, &source_title) {
            return false;
        }
        self.show_downloads_in_title(cx);
        let replacement = if replace {
            Replacement::confirm(&target)
        } else {
            None
        };
        self.prune_download_requests();
        self.download_requests.insert(
            key.clone(),
            DownloadRequest {
                card: card.clone(),
                source: source.clone(),
                bulk_retry: bulk.then(|| BulkRetry {
                    target: target.clone(),
                    engine: self.engine.as_ref().map(Arc::downgrade),
                    demo: self.mode.demo,
                }),
            },
        );
        self.notify_downloads(cx);
        let demo = self.mode.demo;
        let engine = self.engine.clone();
        let personal_session = self.personal_session.clone();
        if demo {
            cx.spawn(async move |this, cx| {
                let _permit = bulk_download_permit(bulk).await;
                for step in 1..=DEMO_DOWNLOAD_STEPS {
                    cx.background_executor().timer(DEMO_DOWNLOAD_STEP).await;
                    let percent = (u32::from(step) * 100 / u32::from(DEMO_DOWNLOAD_STEPS)) as u8;
                    if this
                        .update(cx, |state, cx| {
                            state.set_download_progress(&key, percent, cx)
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                let outcome = if bulk {
                    downloads::write_demo_bulk_file(&target)
                } else {
                    downloads::write_demo_file(&target, replacement)
                }
                .map_err(|error| short_error(&error));
                this.update(cx, |state, cx| state.finish_download(&key, outcome, cx))
                    .ok();
            })
            .detach();
            return true;
        }
        let backend = match (engine, personal_session) {
            (Some(engine), _) => DownloadBackend::Work(engine),
            (None, Some(session)) => DownloadBackend::Personal(session),
            (None, None) => {
                self.finish_download(&key, Err(tr("conversation.notice.not_connected")), cx);
                return true;
            }
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<DownloadEvent>();
        drop(runtime::spawn(async move {
            let _permit = bulk_download_permit(bulk).await;
            let outcome = match backend {
                DownloadBackend::Work(engine) => {
                    save_file(&engine, &card, &target, &source, replacement, bulk, &sender).await
                }
                DownloadBackend::Personal(session) => {
                    save_personal_file(&session, &card, &target, &source, replacement, &sender)
                        .await
                }
            };
            let _ = sender.send(DownloadEvent::Finished(outcome));
        }));
        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                let updated = this.update(cx, |state, cx| match event {
                    DownloadEvent::Progress(percent) => {
                        state.set_download_progress(&key, percent, cx)
                    }
                    DownloadEvent::Finished(outcome) => state.finish_download(&key, outcome, cx),
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
        true
    }

    pub fn set_downloads_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if open {
            self.downloads_peek = false;
        }
        if self.downloads_open != open {
            if open {
                self.downloads_open_in_title = self.downloads_in_title;
            }
            self.downloads_open = open;
            cx.notify();
        }
    }

    /// Whether the title bar shows Downloads. The open list keeps the place it opened from, so a
    /// download starting or the 10 s timer ending does not move it.
    pub fn downloads_button_shown(&self) -> bool {
        if self.downloads_open {
            self.downloads_open_in_title
        } else {
            self.downloads_in_title
        }
    }

    pub fn begin_download(
        &mut self,
        key: DownloadKey,
        name: &str,
        source: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let started = self.downloads.begin(&key, name, source);
        if started {
            self.show_downloads_in_title(cx);
            self.prune_download_requests();
            self.notify_downloads(cx);
        }
        started
    }

    pub fn set_download_progress(
        &mut self,
        key: &DownloadKey,
        percent: u8,
        cx: &mut Context<Self>,
    ) {
        self.downloads.set_progress(key, percent);
        self.notify_downloads(cx);
    }

    pub fn finish_download(
        &mut self,
        key: &DownloadKey,
        outcome: Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        let saved = outcome.is_ok();
        self.downloads.finish(key, outcome);
        if saved {
            self.download_requests.remove(key);
        }
        self.prune_download_requests();
        if saved {
            self.persist_downloads();
        }
        self.hide_downloads_in_title_later(cx);
        self.notify_downloads(cx);
    }

    fn show_downloads_in_title(&mut self, cx: &mut Context<Self>) {
        self.downloads_in_title = true;
        self.downloads_title_generation += 1;
        let first_running = self
            .downloads
            .entries()
            .iter()
            .filter(|entry| matches!(entry.state, downloads::DownloadState::Saving(_)))
            .count()
            == 1;
        if first_running && !self.downloads_open {
            self.peek_downloads(cx);
        }
    }

    fn peek_downloads(&mut self, cx: &mut Context<Self>) {
        self.downloads_peek = true;
        self.downloads_peek_generation += 1;
        let generation = self.downloads_peek_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DOWNLOADS_PEEK_TIME).await;
            this.update(cx, |state, cx| {
                if state.downloads_peek_generation == generation {
                    state.end_downloads_peek(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn end_downloads_peek(&mut self, cx: &mut Context<Self>) {
        if self.downloads_peek {
            self.downloads_peek = false;
            cx.notify();
        }
    }

    fn hide_downloads_in_title_later(&mut self, cx: &mut Context<Self>) {
        if self.any_download_saving() {
            return;
        }
        self.downloads_title_generation += 1;
        let generation = self.downloads_title_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DOWNLOADS_TITLE_LINGER).await;
            this.update(cx, |state, cx| {
                if state.downloads_title_generation == generation && !state.any_download_saving() {
                    state.downloads_in_title = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn any_download_saving(&self) -> bool {
        self.downloads
            .entries()
            .iter()
            .any(|entry| matches!(entry.state, downloads::DownloadState::Saving(_)))
    }

    fn prune_download_requests(&mut self) {
        let downloads = &self.downloads;
        self.download_requests
            .retain(|key, _| downloads.entry(key).is_some());
    }

    fn persist_downloads(&self) {
        if !self.downloads_history_loaded {
            log::warn!("{DOWNLOADS_META_KEY} was not loaded; keeping the existing snapshot");
            return;
        }
        let saved = self.downloads.saved_entries();
        let json = match serde_json::to_string(&saved) {
            Ok(json) => json,
            Err(error) => {
                log::warn!("serializing {DOWNLOADS_META_KEY} failed: {error}");
                return;
            }
        };
        if let Err(error) = self.store.set_meta(DOWNLOADS_META_KEY, &json) {
            log::warn!("saving {DOWNLOADS_META_KEY} failed: {error}");
        }
    }

    fn notify_downloads(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Downloads);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_retry_is_bound_to_original_mode_and_destination() {
        let target = PathBuf::from("/tmp/chosen/report.pdf");
        let retry = BulkRetry {
            target: target.clone(),
            engine: None,
            demo: true,
        };
        assert_eq!(retry.target, target);
        assert!(retry.same_session(true, None));
        assert!(!retry.same_session(false, None));
        let disconnected = BulkRetry {
            target,
            engine: None,
            demo: false,
        };
        assert!(!disconnected.same_session(false, None));
        assert!(!disconnected.same_session(true, None));
    }

    #[gpui_kit::test]
    fn a_confirmed_single_save_keeps_its_destination_after_a_batch_failure(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;
        use teams_core::FileKind;

        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.update(|cx| {
            cx.new(|_| {
                AppState::new(
                    store,
                    crate::app_state::Mode {
                        demo: true,
                        ..Default::default()
                    },
                )
            })
        });
        let earlier = tempfile::tempdir().unwrap();
        let chosen = tempfile::tempdir().unwrap();
        let old_target = earlier.path().join("report.pdf");
        let new_target = chosen.path().join("report.pdf");
        let url = "https://example.invalid/report.pdf";
        let key = DownloadKey::new("chat", "library", url);
        let card = FileCard {
            name: "report.pdf".into(),
            kind: FileKind::Pdf,
            content_type: None,
            size: None,
            open_url: url.into(),
        };
        let source = DownloadSource::Library(teams_core::LibraryFile {
            drive_id: "drive".into(),
            item_id: "item".into(),
            name: card.name.clone(),
            size: 3,
            cached_url: None,
        });
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                // The user selected a new destination while a separate batch
                // attempt failed for the same key.
                assert!(state.downloads.begin(&key, &card.name, "Library"));
                state.downloads.finish(&key, Err("failed batch".into()));
                state.download_requests.insert(
                    key.clone(),
                    DownloadRequest {
                        card: card.clone(),
                        source: source.clone(),
                        bulk_retry: Some(BulkRetry {
                            target: old_target.clone(),
                            engine: None,
                            demo: true,
                        }),
                    },
                );
                assert!(state.start_download(
                    key.clone(),
                    card,
                    source,
                    new_target.clone(),
                    false,
                    cx,
                ));
                assert!(state.download_request(&key).unwrap().bulk_retry.is_none());
            });
        });
        cx.run_until_parked();
        for _ in 0..DEMO_DOWNLOAD_STEPS {
            cx.executor().advance_clock(DEMO_DOWNLOAD_STEP);
            cx.run_until_parked();
        }
        cx.update(|cx| {
            assert_eq!(
                app.read(cx).downloads.state(&key),
                Some(&downloads::DownloadState::Saved(new_target.clone()))
            );
        });
        assert!(new_target.is_file());
        assert!(!old_target.exists());
    }

    #[test]
    fn missing_history_loads_empty_and_remains_writable() {
        let store = store::Store::open_in_memory().unwrap();
        let (downloads, loaded) = load_saved_downloads(&store);
        assert!(loaded);
        assert!(downloads.entries().is_empty());
    }

    #[test]
    fn corrupt_history_is_not_marked_safe_to_overwrite() {
        let store = store::Store::open_in_memory().unwrap();
        store.set_meta(DOWNLOADS_META_KEY, "not json").unwrap();
        let (downloads, loaded) = load_saved_downloads(&store);
        assert!(!loaded);
        assert!(downloads.entries().is_empty());
    }
}

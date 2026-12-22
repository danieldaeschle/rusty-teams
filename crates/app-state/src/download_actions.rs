use std::path::{Path, PathBuf};
use std::time::Duration;

use app_base::channel_files::DownloadSource;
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

/// What a file download was started from, so it can run again after a failure.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub card: FileCard,
    pub source: DownloadSource,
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
    part.finish_from(Some(&card.open_url))
        .map_err(|error| short_error(&error))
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
            },
        );
        self.notify_downloads(cx);
        let demo = self.mode.demo;
        let engine = self.engine.clone();
        let personal_session = self.personal_session.clone();
        if demo {
            cx.spawn(async move |this, cx| {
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
                let outcome = downloads::write_demo_file(&target, replacement)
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
            let outcome = match backend {
                DownloadBackend::Work(engine) => {
                    save_file(&engine, &card, &target, &source, replacement, &sender).await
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

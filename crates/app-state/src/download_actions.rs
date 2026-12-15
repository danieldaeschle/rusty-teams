use std::path::PathBuf;

use app_base::channel_files::DownloadSource;
use app_base::downloads::DownloadKey;
use gpui_kit::Context;
use teams_core::FileCard;

use crate::app_state::{AppEvent, AppState};

/// What a file download was started from, so it can run again after a failure.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub card: FileCard,
    pub source: DownloadSource,
}

impl AppState {
    pub fn remember_download_request(&mut self, key: DownloadKey, request: DownloadRequest) {
        self.download_requests.insert(key, request);
    }

    pub fn download_request(&self, key: &DownloadKey) -> Option<DownloadRequest> {
        self.download_requests.get(key).cloned()
    }

    pub fn open_downloads(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::DownloadsDialog);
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
        self.downloads.finish(key, outcome);
        self.notify_downloads(cx);
    }

    fn notify_downloads(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Downloads);
        cx.notify();
    }
}

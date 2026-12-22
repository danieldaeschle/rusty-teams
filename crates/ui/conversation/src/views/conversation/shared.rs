use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use store::ChannelTabRecord;
use teams_core::{
    DriveEntry, DriveFolder, LibraryConflict, LibraryUpload, LibraryUploadEvent,
    is_library_upload_conflict, is_library_upload_missing, library_error_status,
};

use super::ConversationView;
use crate::app_state::Selection;
use crate::channel_files::{
    Crumb, DownloadSource, LibraryPath, MessageFilter, SharedContent, SharedItem, file_card,
    library_file, shared_items, sorted_entries,
};
use crate::downloads::DownloadKey;
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::runtime;
use crate::views::attachment_tray::display_name;
use crate::views::channel_tabs::{
    ChannelPane, TabAction, TabBarActions, fallback_tab_link, header_title_width, render_tab_bar,
    tab_action,
};
use crate::views::shared_tab::{
    LibraryView, Listing, MessagesView, SharedCommand, SharedRun, SharedScope, render_library,
    render_messages,
};

mod advanced;
use advanced::{
    AdvancedOperation, TransferPicker, UploadTask, read_library_upload, safe_upload_file,
    scan_upload_paths, scan_upload_tree,
};

const LIBRARY_KEY: &str = "library";
const NEW_FOLDER_PLACEHOLDER: &str = "conversation.shared.folder_name";
const ITEM_SCAN_LIMIT: usize = 5000;

#[derive(Clone, Copy)]
enum UploadSource {
    Drop,
    FilePicker,
    FolderPicker,
}

impl UploadSource {
    fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Drop => "drop",
            Self::FilePicker => "file-picker",
            Self::FolderPicker => "folder-picker",
        }
    }
}

#[derive(Clone)]
struct UploadFile {
    path: PathBuf,
    label: String,
    target: DriveFolder,
    root: Option<PathBuf>,
}

struct UploadBatch {
    token: Arc<()>,
    channel_id: String,
    folder: DriveFolder,
    remaining: VecDeque<UploadTask>,
    folders: BTreeMap<PathBuf, DriveFolder>,
    prompt: Option<(UploadFile, UploadPrompt)>,
    failed: usize,
    skipped: usize,
    details: Vec<String>,
}

impl UploadBatch {
    fn detail(&mut self, label: String) {
        if self.details.len() < 5 {
            self.details.push(label);
        }
    }

    fn fail(&mut self, label: String) {
        self.failed += 1;
        self.detail(label);
    }

    fn record_folder(&mut self, relative: PathBuf, folder: Option<DriveFolder>) -> bool {
        let folder =
            folder.filter(|candidate| !self.folders.values().any(|existing| existing == candidate));
        if let Some(folder) = folder {
            self.folders.insert(relative, folder);
            true
        } else {
            self.fail(relative.display().to_string());
            false
        }
    }
}

enum UploadPrompt {
    Conflict(LibraryConflict),
    Missing,
}

enum UploadOutcome {
    Done,
    Conflict(LibraryConflict),
    Missing,
    Failed(String),
}

struct UploadProgress {
    attempt: Arc<()>,
    percent: u8,
    sent: u64,
    total: u64,
    started: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryNoticeKind {
    Create,
    Rename,
    Delete,
    Upload,
    Transfer,
    Download,
}

// Actual submitted requests can outlive the pane, folder, and channel state.
#[derive(Default)]
struct LibraryWrites {
    pending: BTreeMap<(String, String), usize>,
    // Completions overlapping root resolution, or deferred for the visible folder.
    // Cleared on a fresh listing or channel reset.
    changes: BTreeSet<(String, String)>,
}

impl LibraryWrites {
    fn key(folder: &DriveFolder) -> (String, String) {
        (folder.drive_id.clone(), folder.item_id.clone())
    }

    fn begin(&mut self, folder: &DriveFolder) {
        *self.pending.entry(Self::key(folder)).or_default() += 1;
    }

    fn pending(&self, folder: &DriveFolder) -> bool {
        self.pending.contains_key(&Self::key(folder))
    }

    fn finish(&mut self, folder: &DriveFolder) -> bool {
        let key = Self::key(folder);
        let Some(count) = self.pending.get_mut(&key) else {
            return false;
        };
        *count -= 1;
        if *count > 0 {
            return false;
        }
        self.pending.remove(&key);
        true
    }
}

pub(super) struct SharedState {
    scope: SharedScope,
    filter: MessageFilter,
    path: Option<LibraryPath>,
    listing: Listing,
    selected: BTreeSet<usize>,
    generation: u64,
    new_folder_open: bool,
    uploads_running: usize,
    upload_progress: Option<UploadProgress>,
    upload_scan: Option<Arc<()>>,
    upload_batch: Option<UploadBatch>,
    rename_entry: Option<DriveEntry>,
    pending_delete: Vec<DriveEntry>,
    mutation_running: bool,
    writes: LibraryWrites,
    delete_cancel: Option<Arc<AtomicBool>>,
    transfer_picker: Option<TransferPicker>,
    transfer_revision: u64,
    advanced_operation: Option<AdvancedOperation>,
    pub(super) items: Vec<SharedItem>,
    listed_at: Option<Instant>,
    notice: Option<(LibraryNoticeKind, String)>,
}

impl Default for SharedState {
    fn default() -> Self {
        SharedState {
            scope: SharedScope::Library,
            filter: MessageFilter::All,
            path: None,
            listing: Listing::Loading,
            selected: BTreeSet::new(),
            generation: 0,
            new_folder_open: false,
            uploads_running: 0,
            upload_progress: None,
            upload_scan: None,
            upload_batch: None,
            rename_entry: None,
            pending_delete: Vec::new(),
            mutation_running: false,
            writes: LibraryWrites::default(),
            delete_cancel: None,
            transfer_picker: None,
            transfer_revision: 0,
            advanced_operation: None,
            items: Vec::new(),
            listed_at: None,
            notice: None,
        }
    }
}

impl SharedState {
    fn set_library_notice(&mut self, kind: LibraryNoticeKind, message: Option<String>) {
        if let Some(message) = message {
            self.notice = Some((kind, message));
        } else if self
            .notice
            .as_ref()
            .is_some_and(|(active, _)| *active == kind)
        {
            self.notice = None;
        }
    }

    fn select_file(&mut self, index: usize, checked: bool) {
        self.pending_delete.clear();
        let Listing::Ready(entries) = &self.listing else {
            return;
        };
        if checked && entries.get(index).is_some() {
            self.selected.insert(index);
        } else {
            self.selected.remove(&index);
        }
    }

    fn select_all_files(&mut self, checked: bool) {
        self.pending_delete.clear();
        self.selected.clear();
        if checked && let Listing::Ready(entries) = &self.listing {
            self.selected.extend(0..entries.len());
        }
    }

    pub(super) fn entry_at(&self, web_url: &str) -> Option<&DriveEntry> {
        match &self.listing {
            Listing::Ready(entries) => entries.iter().find(|entry| entry.web_url == web_url),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn listing(entries: Vec<DriveEntry>) -> Self {
        SharedState {
            listing: Listing::Ready(entries),
            ..Default::default()
        }
    }

    fn selected_entries(&self) -> Vec<DriveEntry> {
        let Listing::Ready(entries) = &self.listing else {
            return Vec::new();
        };
        self.selected
            .iter()
            .filter_map(|&index| entries.get(index).cloned())
            .collect()
    }

    fn upload_busy(&self) -> bool {
        self.upload_scan.is_some() || self.upload_batch.is_some()
    }

    fn current_write_pending(&self) -> bool {
        self.path
            .as_ref()
            .is_some_and(|path| self.writes.pending(path.current()))
    }

    fn take_pending_writes(&mut self) -> LibraryWrites {
        let mut writes = std::mem::take(&mut self.writes);
        writes.changes.clear();
        writes
    }

    fn record_detached_completion(&mut self, folder: &DriveFolder) {
        if self
            .path
            .as_ref()
            .is_some_and(|path| path.current() == folder)
            || (self.path.is_none() && matches!(self.listing, Listing::Loading))
        {
            self.writes.changes.insert(LibraryWrites::key(folder));
        }
    }

    fn refresh_needed(&self) -> bool {
        self.path.as_ref().is_some_and(|path| {
            self.writes
                .changes
                .contains(&LibraryWrites::key(path.current()))
                && !self.current_write_pending()
                && !self.mutation_running
                && !self.upload_busy()
                && self.transfer_picker.is_none()
                && !self.new_folder_open
                && self.pending_delete.is_empty()
        })
    }

    fn resolve_root(&mut self, root: DriveEntry) {
        let folder = root.folder();
        let key = LibraryWrites::key(&folder);
        // Keep only completions for the resolved root, not unrelated folders.
        self.writes.changes.retain(|changed| changed == &key);
        self.path = Some(LibraryPath::new(Crumb {
            name: root.name.clone(),
            folder,
            web_url: root.web_url,
        }));
    }

    fn cancel_folder_actions(&mut self) {
        self.new_folder_open = false;
        self.rename_entry = None;
        self.pending_delete.clear();
        self.upload_batch = None;
        self.upload_scan = None;
        self.uploads_running = 0;
        self.upload_progress = None;
        self.mutation_running = false;
        if let Some(cancelled) = self.delete_cancel.take() {
            cancelled.store(true, Ordering::Relaxed);
        }
        self.transfer_picker = None;
        if let Some(operation) = self.advanced_operation.take() {
            operation
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn selected_links(&self) -> Option<String> {
        let Listing::Ready(entries) = &self.listing else {
            return None;
        };
        let links = self
            .selected
            .iter()
            .map(|&index| {
                let url = entries.get(index)?.web_url.trim();
                (!url.is_empty()).then_some(url)
            })
            .collect::<Option<Vec<_>>>()?;
        (!links.is_empty()).then(|| links.join("\n"))
    }
}

impl ConversationView {
    fn channel_id(&self) -> Option<String> {
        match &self.current.as_ref()?.selection {
            Selection::Channel(channel_id) => Some(channel_id.clone()),
            Selection::Chat(_) => None,
        }
    }

    pub(super) fn library_notice(&self) -> Option<&String> {
        if !self.shared_active() || self.shared.scope != SharedScope::Library {
            return None;
        }
        self.shared.notice.as_ref().map(|(_, message)| message)
    }

    pub(super) fn shared_active(&self) -> bool {
        self.pane == ChannelPane::Shared && (self.in_feed() || self.in_chat())
    }

    pub(super) fn in_chat(&self) -> bool {
        !self.draft_active
            && self
                .current
                .as_ref()
                .is_some_and(|current| matches!(current.selection, Selection::Chat(_)))
    }

    pub(super) fn reset_channel_tabs(&mut self, cx: &mut Context<Self>) {
        self.pane = ChannelPane::Posts;
        self.tab_links.clear();
        self.shared.cancel_folder_actions();
        let writes = self.shared.take_pending_writes();
        self.shared = SharedState {
            generation: self.shared.generation + 1,
            transfer_revision: self.shared.transfer_revision,
            writes,
            ..SharedState::default()
        };
        if self.channel_details_open {
            self.refresh_shared_items(cx);
        }
        self.reload_channel_tabs(cx);
    }

    pub(super) fn reload_channel_tabs(&mut self, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        let tabs = self
            .channel_id()
            .and_then(|channel_id| store.channel_tabs(&channel_id).ok())
            .unwrap_or_default();
        if tabs != self.channel_tabs {
            self.channel_tabs = tabs;
            cx.notify();
        }
    }

    pub(super) fn render_tab_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.channel_id().filter(|_| self.in_feed())?;
        let title = self
            .current
            .as_ref()
            .map_or("", |current| current.title.as_str());
        let row = self.header_width(window, cx) - 2. * super::HEADER_PADDING;
        let available = if self.tabs_below_title(window, cx) {
            row
        } else {
            row - super::HEADER_LEAD_SIZE - 2. * super::HEADER_GAP - header_title_width(title)
        };
        let view = cx.weak_entity();
        let select = Rc::new(move |pane, cx: &mut App| {
            view.update(cx, |this, cx| this.select_pane(pane, cx)).ok();
        });
        let open = {
            let view = cx.weak_entity();
            Rc::new(move |index: usize, _: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| this.open_channel_tab(index, cx))
                    .ok();
            })
        };
        Some(render_tab_bar(
            &self.channel_tabs,
            self.pane,
            available,
            &TabBarActions { select, open },
        ))
    }

    fn open_channel_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(tab), Some(channel_id)) =
            (self.channel_tabs.get(index).cloned(), self.channel_id())
        else {
            return;
        };
        let resolved = self.tab_links.get(&tab.tab_id).map(String::as_str);
        match tab_action(&tab, resolved) {
            TabAction::Browser(url) => app_base::open_link::open_url(cx, &url),
            TabAction::ResolveLink => self.resolve_tab_link(tab, channel_id, cx),
        }
    }

    fn resolve_tab_link(
        &mut self,
        tab: ChannelTabRecord,
        channel_id: String,
        cx: &mut Context<Self>,
    ) {
        let fallback = fallback_tab_link(&tab, &channel_id);
        let state = self.app.read(cx);
        let engine = state.engine.clone().filter(|_| !state.mode.demo);
        let Some(engine) = engine else {
            app_base::open_link::open_url(cx, &fallback);
            return;
        };
        let tab_id = tab.tab_id;
        let lookup = {
            let tab_id = tab_id.clone();
            runtime::spawn(async move { engine.channel_tab_web_url(&channel_id, &tab_id).await })
        };
        cx.spawn(async move |this, cx| {
            let link = lookup.await.ok().and_then(Result::ok).flatten();
            this.update(cx, |this, cx| {
                let target = match link {
                    Some(link) => {
                        this.tab_links.insert(tab_id, link.clone());
                        link
                    }
                    None => fallback,
                };
                app_base::open_link::open_url(cx, &target);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn select_pane(&mut self, pane: ChannelPane, cx: &mut Context<Self>) {
        if self.pane == pane {
            return;
        }
        self.pane = pane;
        self.shared.selected.clear();
        if pane != ChannelPane::Shared {
            self.shared.cancel_folder_actions();
        }
        if pane == ChannelPane::Shared {
            self.refresh_shared_items(cx);
            if self.in_chat() {
                self.shared.scope = SharedScope::Messages;
            } else {
                self.load_library(cx);
            }
        }
        if pane == ChannelPane::Recap {
            self.open_recap_pane(cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_shared_items(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        let records = store
            .messages(&conversation_id, None, ITEM_SCAN_LIMIT)
            .unwrap_or_default();
        self.shared.items = shared_items(&records);
    }

    fn download_library_entry(
        &mut self,
        conversation_id: &str,
        entry: &DriveEntry,
        cx: &mut Context<Self>,
    ) {
        let source =
            DownloadSource::Library(library_file(entry, self.shared.listed_at, Instant::now()));
        self.activate_file(conversation_id, LIBRARY_KEY, file_card(entry), source, cx);
    }

    fn library_entry(&self, index: usize) -> Option<DriveEntry> {
        match &self.shared.listing {
            Listing::Ready(entries) => entries.get(index).cloned(),
            _ => None,
        }
    }

    fn library_download_states(
        &self,
        downloads: &crate::downloads::Downloads,
    ) -> Vec<Option<crate::downloads::DownloadState>> {
        let conversation_id = self.conversation_id().unwrap_or_default();
        let Listing::Ready(entries) = &self.shared.listing else {
            return Vec::new();
        };
        entries
            .iter()
            .map(|entry| {
                let key = DownloadKey::new(&conversation_id, LIBRARY_KEY, &entry.web_url);
                downloads.state(&key).cloned()
            })
            .collect()
    }

    pub(super) fn item_download_states(
        &self,
        downloads: &crate::downloads::Downloads,
    ) -> Vec<Option<crate::downloads::DownloadState>> {
        let conversation_id = self.conversation_id().unwrap_or_default();
        self.shared
            .items
            .iter()
            .map(|item| match &item.content {
                SharedContent::File(card) => {
                    let key = DownloadKey::new(&conversation_id, &item.message_id, &card.open_url);
                    downloads.state(&key).cloned()
                }
                SharedContent::Link(_) => None,
            })
            .collect()
    }

    pub(super) fn render_shared(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let run: SharedRun = Rc::new(move |command, window, cx| {
            view.update(cx, |this, cx| this.run_shared(command, window, cx))
                .ok();
        });
        let state = self.app.read(cx);
        let downloads = &state.downloads;
        match self.shared.scope {
            SharedScope::Library => {
                let progress = self.shared.upload_progress.as_ref();
                let status = (self.shared.uploads_running > 0).then(|| {
                    if let Some(progress) = progress.filter(|progress| progress.total > 0) {
                        let elapsed = progress.started.elapsed().as_secs_f64().max(0.001);
                        tr_with(
                            "shared_tab.upload_progress",
                            &[
                                ("count", &self.shared.uploads_running.to_string()),
                                ("percent", &progress.percent.to_string()),
                                ("sent", &crate::format::file_size_label(progress.sent)),
                                ("total", &crate::format::file_size_label(progress.total)),
                                (
                                    "speed",
                                    &crate::format::file_size_label(
                                        (progress.sent as f64 / elapsed) as u64,
                                    ),
                                ),
                            ],
                        )
                    } else {
                        tr_with(
                            "shared_tab.upload_remaining",
                            &[("count", &self.shared.uploads_running.to_string())],
                        )
                    }
                });
                let status = self
                    .shared
                    .advanced_operation
                    .as_ref()
                    .map(|operation| operation.status.clone())
                    .or(status);
                let percent = self
                    .shared
                    .advanced_operation
                    .as_ref()
                    .and_then(|op| op.percent)
                    .or_else(|| {
                        progress
                            .filter(|progress| progress.total > 0)
                            .map(|progress| progress.percent)
                    });
                let delete_confirmation = match self.shared.pending_delete.as_slice() {
                    [] => None,
                    [entry] => Some(tr_with("shared_tab.delete_one", &[("name", &entry.name)])),
                    entries => Some(tr_with(
                        "shared_tab.delete_many",
                        &[("count", &entries.len().to_string())],
                    )),
                };
                let conflict = self
                    .shared
                    .upload_batch
                    .as_ref()
                    .and_then(|batch| batch.prompt.as_ref())
                    .and_then(|(file, prompt)| match prompt {
                        UploadPrompt::Conflict(item) => {
                            Some((file.label.as_str(), item.can_replace()))
                        }
                        UploadPrompt::Missing => None,
                    });
                let missing = self
                    .shared
                    .upload_batch
                    .as_ref()
                    .and_then(|batch| batch.prompt.as_ref())
                    .and_then(|(file, prompt)| {
                        matches!(prompt, UploadPrompt::Missing).then(|| file.label.clone())
                    });
                render_library(
                    LibraryView {
                        destination: self
                            .shared
                            .transfer_picker
                            .as_ref()
                            .map(TransferPicker::view),
                        path: self.shared.path.as_ref(),
                        listing: &self.shared.listing,
                        selected: &self.shared.selected,
                        new_folder: self
                            .new_folder_input
                            .as_ref()
                            .filter(|_| self.shared.new_folder_open),
                        renaming: self.shared.rename_entry.is_some(),
                        delete_confirmation: delete_confirmation.as_deref(),
                        conflict,
                        missing: missing.as_deref(),
                        progress: percent,
                        writable: !state.mode.read_only,
                        busy: self.shared.mutation_running
                            || self.shared.current_write_pending()
                            || self.shared.upload_busy()
                            || self.shared.transfer_picker.is_some(),
                        generation: self.shared.generation,
                        status: status.as_deref(),
                        download_states: self.library_download_states(downloads),
                    },
                    &run,
                )
            }
            SharedScope::Messages => render_messages(
                MessagesView {
                    items: &self.shared.items,
                    filter: self.shared.filter,
                    download_states: self.item_download_states(downloads),
                    has_library: !self.in_chat(),
                },
                &run,
            ),
        }
    }

    pub(super) fn run_shared(
        &mut self,
        command: SharedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conversation_id = self.conversation_id().unwrap_or_default();
        if matches!(
            command,
            SharedCommand::Rename(..)
                | SharedCommand::Delete(..)
                | SharedCommand::DeleteSelected(_)
                | SharedCommand::ConfirmDelete
                | SharedCommand::SubmitName
                | SharedCommand::ToggleNewFolder
                | SharedCommand::Upload(_)
                | SharedCommand::UploadFolder(_)
                | SharedCommand::CreateMissingUpload
                | SharedCommand::Transfer(..)
                | SharedCommand::TransferSelected(..)
                | SharedCommand::ConfirmTransfer(..)
                | SharedCommand::ReplaceUpload
                | SharedCommand::KeepBothUpload
        ) && (self.app.read(cx).mode.read_only
            || self.pane != ChannelPane::Shared
            || self.shared.scope != SharedScope::Library
            || self.channel_id().is_none())
        {
            return;
        }
        let busy = self.shared.mutation_running
            || self.shared.current_write_pending()
            || self.shared.upload_busy()
            || self.shared.transfer_picker.is_some();
        if busy
            && matches!(
                command,
                SharedCommand::Rename(..)
                    | SharedCommand::Delete(..)
                    | SharedCommand::DeleteSelected(_)
                    | SharedCommand::ToggleNewFolder
                    | SharedCommand::Upload(_)
                    | SharedCommand::UploadFolder(_)
                    | SharedCommand::Transfer(..)
                    | SharedCommand::TransferSelected(..)
                    | SharedCommand::Retry
                    | SharedCommand::SubmitName
            )
        {
            return;
        }
        match command {
            SharedCommand::Scope(scope) => {
                if self.shared.scope != scope {
                    self.shared.selected.clear();
                }
                self.shared.scope = scope;
                if scope == SharedScope::Messages {
                    self.shared.cancel_folder_actions();
                    self.refresh_shared_items(cx);
                } else if self.channel_id().is_some()
                    && !self.shared.upload_busy()
                    && !self.shared.mutation_running
                {
                    self.load_library(cx);
                }
                cx.notify();
            }
            SharedCommand::Filter(filter) => {
                self.shared.filter = filter;
                cx.notify();
            }
            SharedCommand::Crumb(index) => {
                if let Some(path) = self.shared.path.as_mut() {
                    path.go_to(index);
                }
                self.shared.cancel_folder_actions();
                self.shared.notice = None;
                self.load_library(cx);
            }
            SharedCommand::SelectFile(index, checked) => {
                self.shared.select_file(index, checked);
                cx.notify();
            }
            SharedCommand::SelectAllFiles(checked) => {
                self.shared.select_all_files(checked);
                cx.notify();
            }
            SharedCommand::CopySelectedLinks => {
                if let Some(links) = self.shared.selected_links() {
                    cx.write_to_clipboard(ClipboardItem::new_string(links));
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(tr("common.copied"), None, cx)
                    });
                }
            }
            SharedCommand::Open(index) => {
                let Some(entry) = self.library_entry(index) else {
                    return;
                };
                if entry.is_folder() {
                    if let Some(path) = self.shared.path.as_mut() {
                        path.enter(&entry);
                    }
                    self.shared.cancel_folder_actions();
                    self.shared.notice = None;
                    self.load_library(cx);
                } else {
                    let card = file_card(&entry);
                    let source = DownloadSource::Library(library_file(
                        &entry,
                        self.shared.listed_at,
                        Instant::now(),
                    ));
                    if !self.preview_file(card.clone(), source.clone(), LIBRARY_KEY, window, cx) {
                        self.activate_file(&conversation_id, LIBRARY_KEY, card, source, cx);
                    }
                }
            }
            SharedCommand::OpenInBrowser(index) => {
                if let Some(entry) = self.library_entry(index) {
                    app_base::open_link::open_url(cx, &entry.web_url);
                }
            }
            SharedCommand::Download(index) => {
                if let Some(entry) = self.library_entry(index) {
                    self.download_library_entry(&conversation_id, &entry, cx);
                }
            }
            SharedCommand::DownloadTree(index, generation) => {
                if generation == self.shared.generation
                    && let Some(entry) = self.library_entry(index)
                {
                    self.pick_bulk_download(vec![entry], cx);
                }
            }
            SharedCommand::DownloadSelected(generation) => {
                if generation == self.shared.generation {
                    self.pick_bulk_download(self.shared.selected_entries(), cx);
                }
            }
            SharedCommand::CopyLink(index) => {
                if let Some(entry) = self.library_entry(index) {
                    cx.write_to_clipboard(ClipboardItem::new_string(entry.web_url));
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(
                            crate::i18n::tr("conversation.notice.link_copied"),
                            None,
                            cx,
                        )
                    });
                }
            }
            SharedCommand::Rename(index, generation) => {
                if generation == self.shared.generation
                    && let Some(entry) = self.library_entry(index)
                {
                    self.open_name_input(Some(entry), window, cx);
                }
            }
            SharedCommand::Delete(index, generation) => {
                if generation == self.shared.generation
                    && let Some(entry) = self.library_entry(index)
                {
                    self.begin_delete(vec![entry], cx);
                }
            }
            SharedCommand::DeleteSelected(generation) => {
                if generation == self.shared.generation {
                    self.begin_delete(self.shared.selected_entries(), cx);
                }
            }
            SharedCommand::Transfer(index, generation, action) => {
                if generation == self.shared.generation
                    && let Some(entry) = self.library_entry(index)
                {
                    self.begin_transfer(vec![entry], action, cx);
                }
            }
            SharedCommand::TransferSelected(generation, action) => {
                if generation == self.shared.generation {
                    self.begin_transfer(self.shared.selected_entries(), action, cx);
                }
            }
            SharedCommand::DestinationFolder(index, revision) => {
                self.destination_folder(index, revision, cx)
            }
            SharedCommand::DestinationCrumb(index, revision) => {
                self.destination_crumb(index, revision, cx)
            }
            SharedCommand::DestinationChannel(revision) => self.destination_channel(revision, cx),
            SharedCommand::DestinationSite(index, revision) => {
                self.destination_site(Some(index), revision, cx)
            }
            SharedCommand::DestinationOneDrive(revision) => {
                self.destination_site(None, revision, cx)
            }
            SharedCommand::ConfirmTransfer(revision) => self.confirm_transfer(revision, cx),
            SharedCommand::CancelTransfer => {
                self.shared.transfer_picker = None;
                cx.notify();
            }
            SharedCommand::ConfirmDelete => self.confirm_library_delete(cx),
            SharedCommand::CancelDelete => {
                self.shared.pending_delete.clear();
                cx.notify();
            }
            SharedCommand::SubmitName => self.create_folder(cx),
            SharedCommand::CancelName => {
                self.close_new_folder(cx);
            }
            SharedCommand::ReplaceUpload => self.choose_upload(true, cx),
            SharedCommand::CreateMissingUpload => self.create_missing_upload(cx),
            SharedCommand::KeepBothUpload => self.choose_upload(false, cx),
            SharedCommand::CancelUpload => {
                if let Some(batch) = self.shared.upload_batch.as_mut() {
                    if batch.prompt.take().is_some() {
                        batch.skipped += 1;
                        log::info!("library action=upload choice=cancel");
                        self.start_next_upload(cx);
                    }
                }
            }
            SharedCommand::Retry => {
                self.shared.cancel_folder_actions();
                self.load_library(cx);
            }
            SharedCommand::ToggleNewFolder => self.toggle_new_folder(window, cx),
            SharedCommand::Upload(generation) => {
                if self.shared.generation == generation {
                    self.pick_upload(UploadSource::FilePicker, cx);
                }
            }
            SharedCommand::UploadFolder(generation) => {
                if self.shared.generation == generation {
                    self.pick_upload(UploadSource::FolderPicker, cx);
                }
            }
            SharedCommand::OpenSharePoint => {
                if let Some(path) = &self.shared.path {
                    app_base::open_link::open_url(cx, path.current_web_url());
                }
            }
            SharedCommand::OpenItem(index) => {
                let Some(item) = self.shared.items.get(index).cloned() else {
                    return;
                };
                match item.content {
                    SharedContent::File(card) => {
                        if !self.preview_file(
                            card.clone(),
                            DownloadSource::Share,
                            &item.message_id,
                            window,
                            cx,
                        ) {
                            self.activate_file(
                                &conversation_id,
                                &item.message_id,
                                card,
                                DownloadSource::Share,
                                cx,
                            )
                        }
                    }
                    SharedContent::Link(url) => app_base::open_link::open_url(cx, &url),
                }
            }
            SharedCommand::JumpToPost(index) => {
                let Some(message_id) = self
                    .shared
                    .items
                    .get(index)
                    .map(|item| item.message_id.clone())
                else {
                    return;
                };
                // jump_to_post only leaves the Shared pane for channels; a chat would scroll behind it.
                self.pane = ChannelPane::Posts;
                self.jump_to_message(&conversation_id, &message_id, cx);
            }
        }
        self.refresh_detached_change(cx);
    }

    fn load_library(&mut self, cx: &mut Context<Self>) {
        let Some(channel_id) = self.channel_id() else {
            return;
        };
        self.shared.generation += 1;
        self.shared.writes.changes.clear();
        self.shared.selected.clear();
        self.shared.new_folder_open = false;
        self.shared.rename_entry = None;
        self.shared.pending_delete.clear();
        let generation = self.shared.generation;
        self.shared.listing = Listing::Loading;
        cx.notify();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let folder = self.shared.path.as_ref().map(|path| path.current().clone());
        if demo {
            self.load_demo_library(&channel_id, folder.is_none());
            return;
        }
        let Some(engine) = engine else {
            self.shared.listing =
                Listing::Failed(crate::i18n::tr("conversation.notice.not_connected"));
            return;
        };
        let receiver = runtime::spawn(async move {
            let (root, target) = match folder {
                Some(folder) => (None, folder),
                None => {
                    let root = engine.channel_library_root(&channel_id).await?;
                    let target = root.folder();
                    (Some(root), target)
                }
            };
            let entries = engine.library_children(&target).await?;
            Ok::<_, teams_core::Error>((root, entries))
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(loaded)) => Ok(loaded),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                this.finish_library_load(generation, outcome, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_library_load(
        &mut self,
        generation: u64,
        outcome: Result<(Option<DriveEntry>, Vec<DriveEntry>), String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.shared.generation {
            return;
        }
        match outcome {
            Ok((root, entries)) => {
                if let Some(root) = root {
                    self.shared.resolve_root(root);
                }
                self.shared.listing = Listing::Ready(sorted_entries(entries));
                self.shared.listed_at = Some(Instant::now());
            }
            Err(reason) => self.shared.listing = Listing::Failed(reason),
        }
        // A stale completion during root resolution can only be reconciled
        // once the root has an identity. A failed root lookup has no listing.
        if self.shared.path.is_none() {
            self.shared.writes.changes.clear();
        }
        self.refresh_detached_change(cx);
        cx.notify();
    }

    fn library_write_current(&self, folder: &DriveFolder) -> bool {
        self.shared_active()
            && self.shared.scope == SharedScope::Library
            && self
                .shared
                .path
                .as_ref()
                .is_some_and(|path| path.current() == folder)
    }

    // Always retire a locally settled request, even if its old UI token is invalid.
    // A timeout or unconfirmed receipt is not proof of remote completion.
    // The active operation takes care of its own refresh and notices.
    // A detached write refreshes only the last completion for this folder.
    fn finish_submitted_write(
        &mut self,
        folder: &DriveFolder,
        detached: bool,
        cx: &mut Context<Self>,
    ) {
        let last = self.shared.writes.finish(folder);
        if !last || !detached {
            return;
        }
        if !self.shared_active() || self.shared.scope != SharedScope::Library {
            return;
        }
        self.shared.record_detached_completion(folder);
        self.refresh_detached_change(cx);
        cx.notify();
    }

    fn refresh_detached_change(&mut self, cx: &mut Context<Self>) {
        if self.shared_active()
            && self.shared.scope == SharedScope::Library
            && self.shared.refresh_needed()
        {
            self.load_library(cx);
        }
    }

    fn load_demo_library(&mut self, channel_id: &str, at_root: bool) {
        if at_root {
            let name = self
                .current
                .as_ref()
                .map(|current| current.title.clone())
                .unwrap_or_default();
            let root = self.demo_library.root(channel_id, &name);
            self.shared.path = Some(LibraryPath::new(Crumb {
                name: root.name.clone(),
                folder: root.folder(),
                web_url: root.web_url,
            }));
        }
        let Some(path) = &self.shared.path else {
            return;
        };
        let entries = self.demo_library.children(&path.current().item_id);
        self.shared.listing = Listing::Ready(sorted_entries(entries));
    }

    fn toggle_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.new_folder_open {
            self.close_new_folder(cx);
            return;
        }
        self.open_name_input(None, window, cx);
    }

    fn open_name_input(
        &mut self,
        entry: Option<DriveEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shared.pending_delete.clear();
        let name = entry
            .as_ref()
            .map(|entry| entry.name.clone())
            .unwrap_or_default();
        self.shared.rename_entry = entry;
        let input = match &self.new_folder_input {
            Some(input) => input.clone(),
            None => {
                let input = cx
                    .new(|cx| InputState::new(window, cx).placeholder(tr(NEW_FOLDER_PLACEHOLDER)));
                let subscription = cx.subscribe_in(&input, window, Self::on_new_folder_event);
                self._subscriptions.push(subscription);
                self.new_folder_input = Some(input.clone());
                input
            }
        };
        input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        self.shared.new_folder_open = true;
        cx.notify();
    }

    fn on_new_folder_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.create_folder(cx);
            self.refresh_detached_change(cx);
        }
    }

    pub(super) fn close_new_folder(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.shared.new_folder_open {
            return false;
        }
        self.shared.new_folder_open = false;
        self.shared.rename_entry = None;
        cx.notify();
        true
    }

    fn create_folder(&mut self, cx: &mut Context<Self>) {
        if !self.shared.new_folder_open
            || self.app.read(cx).mode.read_only
            || self.pane != ChannelPane::Shared
            || self.shared.scope != SharedScope::Library
            || self.channel_id().is_none()
            || self.shared.upload_busy()
            || self.shared.mutation_running
            || self.shared.current_write_pending()
        {
            return;
        }
        let Some(input) = self.new_folder_input.clone() else {
            return;
        };
        let name = input.read(cx).value().trim().to_owned();
        let Some(parent) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        if name.is_empty() {
            return;
        }
        self.shared.new_folder_open = false;
        if let Some(entry) = self.shared.rename_entry.take() {
            if name != entry.name {
                self.rename_item(parent, entry, name, cx);
            } else {
                cx.notify();
            }
            return;
        }
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            self.demo_library.create_folder(&parent.item_id, &name);
            self.shared
                .set_library_notice(LibraryNoticeKind::Create, None);
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        let generation = self.shared.generation;
        self.shared.mutation_running = true;
        self.shared.writes.begin(&parent);
        let target = parent.clone();
        let receiver =
            runtime::spawn(async move { engine.create_library_folder(&target, &name).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                let active =
                    this.shared.generation == generation && this.library_write_current(&parent);
                this.finish_submitted_write(&parent, !active, cx);
                if !active {
                    return;
                }
                this.shared.mutation_running = false;
                this.finish_change(
                    &parent,
                    outcome,
                    &crate::i18n::tr("conversation.notice.folder_not_created"),
                    cx,
                )
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn begin_delete(&mut self, entries: Vec<DriveEntry>, cx: &mut Context<Self>) {
        if entries.is_empty() || self.shared.path.is_none() {
            return;
        }
        self.close_new_folder(cx);
        self.shared.pending_delete = entries;
        cx.notify();
    }

    fn confirm_library_delete(&mut self, cx: &mut Context<Self>) {
        if self.shared.mutation_running
            || self.shared.current_write_pending()
            || self.shared.upload_busy()
        {
            return;
        }
        let entries = std::mem::take(&mut self.shared.pending_delete);
        let Some(folder) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let count = entries.len();
        log::info!("library action=delete start count={count}");
        if demo {
            let failed = entries
                .iter()
                .filter(|entry| !self.demo_library.delete_item(&folder.item_id, &entry.id))
                .count();
            self.shared.set_library_notice(
                LibraryNoticeKind::Delete,
                (failed > 0).then(|| {
                    tr_with(
                        "shared_tab.delete_failed",
                        &[("count", &failed.to_string())],
                    )
                }),
            );
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            self.shared.set_library_notice(
                LibraryNoticeKind::Delete,
                Some(tr("conversation.notice.not_connected")),
            );
            cx.notify();
            return;
        };
        let generation = self.shared.generation;
        self.shared.mutation_running = true;
        self.shared.writes.begin(&folder);
        let target = folder.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.shared.delete_cancel = Some(cancelled.clone());
        let running = cancelled.clone();
        let receiver = runtime::spawn(async move {
            let mut failed = 0;
            for entry in entries {
                if running.load(Ordering::Relaxed) {
                    break;
                }
                match engine.delete_library_item(&target, &entry, &running).await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        failed += 1;
                        log::info!(
                            "library action=delete result={}",
                            library_error_status(&error)
                        );
                    }
                }
            }
            failed
        });
        cx.spawn(async move |this, cx| {
            let outcome = receiver.await;
            this.update(cx, |this, cx| {
                let active = this.shared.generation == generation
                    && this.library_write_current(&folder)
                    && this
                        .shared
                        .delete_cancel
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &cancelled));
                this.finish_submitted_write(&folder, !active, cx);
                if !active {
                    return;
                }
                this.shared.delete_cancel = None;
                this.shared.mutation_running = false;
                match outcome {
                    Ok(0) => {
                        log::info!("library action=delete result=ok count={count}");
                        this.shared
                            .set_library_notice(LibraryNoticeKind::Delete, None);
                    }
                    Ok(failed) => {
                        this.shared.set_library_notice(
                            LibraryNoticeKind::Delete,
                            Some(tr_with(
                                "shared_tab.delete_failed",
                                &[("count", &failed.to_string())],
                            )),
                        );
                    }
                    Err(_) => {
                        this.shared.set_library_notice(
                            LibraryNoticeKind::Delete,
                            Some(tr("shared_tab.change_failed")),
                        );
                    }
                }
                this.load_library(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn rename_item(
        &mut self,
        folder: DriveFolder,
        entry: DriveEntry,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        log::info!("library action=rename start");
        if demo {
            let succeeded = self
                .demo_library
                .rename_item(&folder.item_id, &entry.id, &name);
            self.shared.set_library_notice(
                LibraryNoticeKind::Rename,
                (!succeeded).then(|| tr("shared_tab.change_failed")),
            );
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            self.shared.set_library_notice(
                LibraryNoticeKind::Rename,
                Some(tr("conversation.notice.not_connected")),
            );
            cx.notify();
            return;
        };
        self.shared.mutation_running = true;
        self.shared.writes.begin(&folder);
        let generation = self.shared.generation;
        let target = folder.clone();
        let receiver =
            runtime::spawn(async move { engine.rename_library_item(&target, &entry, &name).await });
        cx.spawn(async move |this, cx| {
            let outcome = receiver.await;
            this.update(cx, |this, cx| {
                let active =
                    this.shared.generation == generation && this.library_write_current(&folder);
                this.finish_submitted_write(&folder, !active, cx);
                if !active {
                    return;
                }
                this.shared.mutation_running = false;
                match outcome {
                    Ok(Ok(())) => {
                        log::info!("library action=rename result=ok");
                        this.shared
                            .set_library_notice(LibraryNoticeKind::Rename, None);
                    }
                    Ok(Err(error)) => {
                        log::info!(
                            "library action=rename result={}",
                            library_error_status(&error)
                        );
                        this.shared.set_library_notice(
                            LibraryNoticeKind::Rename,
                            Some(format!(
                                "{}: {}",
                                tr("shared_tab.change_failed"),
                                short_error(&error)
                            )),
                        );
                    }
                    Err(_) => this.shared.set_library_notice(
                        LibraryNoticeKind::Rename,
                        Some(tr("shared_tab.change_failed")),
                    ),
                }
                this.load_library(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_change(
        &mut self,
        folder: &DriveFolder,
        outcome: Result<(), String>,
        failure: &str,
        cx: &mut Context<Self>,
    ) {
        self.shared.set_library_notice(
            LibraryNoticeKind::Create,
            outcome.err().map(|reason| format!("{failure}: {reason}")),
        );
        let still_open = self
            .shared
            .path
            .as_ref()
            .is_some_and(|path| path.current() == folder);
        if still_open {
            self.load_library(cx);
        } else {
            cx.notify();
        }
    }

    fn pick_upload(&mut self, source: UploadSource, cx: &mut Context<Self>) {
        let generation = self.shared.generation;
        let folder_picker = matches!(source, UploadSource::FolderPicker);
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: !folder_picker,
            directories: folder_picker,
            multiple: !folder_picker,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                this.update(cx, |this, cx| {
                    if this.shared.generation == generation && this.shared_active() {
                        this.start_upload_scan(paths, source, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(super) fn upload_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.start_upload_scan(paths, UploadSource::Drop, cx);
    }

    fn start_upload_scan(
        &mut self,
        paths: Vec<PathBuf>,
        source: UploadSource,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty()
            || !self.shared_active()
            || self.shared.scope != SharedScope::Library
            || self.shared.upload_busy()
            || self.shared.mutation_running
            || self.shared.current_write_pending()
            || self.shared.path.is_none()
            || self.shared.transfer_picker.is_some()
            || self.app.read(cx).mode.read_only
            || self.channel_id().is_none()
        {
            return;
        }
        let generation = self.shared.generation;
        let token = Arc::new(());
        self.shared.upload_scan = Some(token.clone());
        self.shared.uploads_running = paths.len();
        let source_name = source.diagnostic_name();
        log::info!(
            "library action=upload-scan source={source_name} start selected={}",
            paths.len()
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if matches!(source, UploadSource::FolderPicker) {
                        let root = paths.first().ok_or("no-eligible-items")?;
                        scan_upload_tree(root).map_err(|_| "tree-unreadable-or-limit")
                    } else {
                        scan_upload_paths(&paths)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if !this
                    .shared
                    .upload_scan
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &token))
                {
                    return;
                }
                this.shared.upload_scan = None;
                this.shared.uploads_running = 0;
                cx.notify();
                if this.shared.generation != generation
                    || !this.shared_active()
                    || this.shared.scope != SharedScope::Library
                    || this.shared.upload_busy()
                    || this.shared.mutation_running
                    || this.shared.current_write_pending()
                    || this.shared.transfer_picker.is_some()
                    || this.app.read(cx).mode.read_only
                {
                    this.refresh_detached_change(cx);
                    return;
                }
                let elapsed = started.elapsed().as_millis();
                match result {
                    Ok((tasks, skipped, details)) if !tasks.is_empty() => {
                        let folders = tasks
                            .iter()
                            .filter(|task| matches!(task, UploadTask::Folder { .. }))
                            .count();
                        log::info!(
                            "library action=upload-scan source={source_name} result=ok folders={folders} files={} skipped={skipped} elapsed_ms={elapsed}",
                            tasks.len() - folders
                        );
                        this.begin_upload_batch(tasks, skipped, details, cx);
                    }
                    Ok(_) => {
                        log::info!("library action=upload-scan source={source_name} result=failed reason=no-eligible-items elapsed_ms={elapsed}");
                        this.shared.set_library_notice(
                            LibraryNoticeKind::Upload,
                            Some(tr("shared_tab.upload_tree_failed")),
                        );
                        cx.notify();
                    }
                    Err(reason) => {
                        log::info!("library action=upload-scan source={source_name} result=failed reason={reason} elapsed_ms={elapsed}");
                        this.shared.set_library_notice(
                            LibraryNoticeKind::Upload,
                            Some(tr("shared_tab.upload_tree_failed")),
                        );
                        cx.notify();
                    }
                }
                this.refresh_detached_change(cx);
            })
            .ok();
        })
        .detach();
    }

    fn begin_upload_batch(
        &mut self,
        tasks: VecDeque<UploadTask>,
        skipped: usize,
        details: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if tasks.is_empty()
            || !self.shared_active()
            || self.shared.upload_busy()
            || self.shared.mutation_running
            || self.shared.current_write_pending()
            || self.shared.path.is_none()
            || self.shared.transfer_picker.is_some()
            || self.app.read(cx).mode.read_only
            || self.shared.scope != SharedScope::Library
        {
            return;
        }
        let Some(folder) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        let Some(channel_id) = self.channel_id() else {
            return;
        };
        self.close_new_folder(cx);
        self.shared.pending_delete.clear();
        let mut folders = BTreeMap::new();
        folders.insert(PathBuf::new(), folder.clone());
        log::info!(
            "library action=upload-batch start count={} skipped={skipped}",
            tasks.len()
        );
        self.shared.upload_batch = Some(UploadBatch {
            channel_id,
            folder,
            token: Arc::new(()),
            remaining: tasks,
            folders,
            prompt: None,
            failed: 0,
            skipped,
            details,
        });
        self.start_next_upload(cx);
    }

    fn batch_current(&self, token: &Arc<()>) -> bool {
        self.pane == ChannelPane::Shared
            && self.shared.scope == SharedScope::Library
            && self.shared.upload_batch.as_ref().is_some_and(|batch| {
                Arc::ptr_eq(&batch.token, token)
                    && self.channel_id().as_deref() == Some(batch.channel_id.as_str())
                    && self
                        .shared
                        .path
                        .as_ref()
                        .is_some_and(|path| path.current() == &batch.folder)
            })
    }

    fn start_next_upload(&mut self, cx: &mut Context<Self>) {
        self.shared.upload_progress = None;
        loop {
            let Some(batch) = self.shared.upload_batch.as_mut() else {
                return;
            };
            let Some(task) = batch.remaining.pop_front() else {
                let (failed, skipped) = (batch.failed, batch.skipped);
                let details = batch.details.join(" · ");
                log::info!(
                    "library action=upload-batch result=finished failed={failed} skipped={skipped}"
                );
                self.shared.upload_batch = None;
                self.shared.uploads_running = 0;
                if failed + skipped > 0 {
                    let status = tr_with(
                        "shared_tab.batch_result",
                        &[
                            ("failed", &failed.to_string()),
                            ("skipped", &skipped.to_string()),
                        ],
                    );
                    self.shared.set_library_notice(
                        LibraryNoticeKind::Upload,
                        Some(if details.is_empty() {
                            status
                        } else {
                            format!("{status} — {details}")
                        }),
                    );
                } else {
                    self.shared
                        .set_library_notice(LibraryNoticeKind::Upload, None);
                }
                self.load_library(cx);
                return;
            };
            let token = batch.token.clone();
            self.shared.uploads_running = batch.remaining.len() + 1;
            cx.notify();
            match task {
                UploadTask::Folder {
                    path,
                    relative,
                    root,
                } => {
                    let parent_key = relative.parent().unwrap_or(std::path::Path::new(""));
                    let Some(parent) = batch.folders.get(parent_key).cloned() else {
                        batch.fail(relative.display().to_string());
                        continue;
                    };
                    self.ensure_upload_folder(token, parent, path, relative, root, cx);
                    return;
                }
                UploadTask::File { path, parent, root } => {
                    let label = parent.join(display_name(&path)).display().to_string();
                    let Some(target) = batch.folders.get(&parent).cloned() else {
                        batch.fail(label);
                        continue;
                    };
                    self.lookup_upload_file(
                        token,
                        UploadFile {
                            path,
                            label,
                            target,
                            root,
                        },
                        cx,
                    );
                    return;
                }
            }
        }
    }

    fn ensure_upload_folder(
        &mut self,
        token: Arc<()>,
        parent: DriveFolder,
        path: PathBuf,
        relative: PathBuf,
        root: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let name = display_name(&path);
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        cx.spawn(async move |this, cx| {
            let valid = cx
                .background_executor()
                .spawn(async move { safe_upload_file(&path, Some(&root)) && path.is_dir() })
                .await;
            let name_for_demo = name.clone();
            let submitted = valid && !demo && engine.is_some();
            let current = this
                .update(cx, |this, cx| {
                    let active = this.batch_current(&token) && !this.app.read(cx).mode.read_only;
                    if active && submitted {
                        this.shared.writes.begin(&parent);
                    }
                    active
                })
                .unwrap_or(false);
            if !current {
                return;
            }
            let folder = if !valid {
                None
            } else if demo {
                this.update(cx, |this, _| {
                    this.demo_library
                        .ensure_folder(&parent.item_id, &name_for_demo)
                })
                .ok()
                .flatten()
            } else if let Some(engine) = engine {
                let target = parent.clone();
                let receiver =
                    runtime::spawn(
                        async move { engine.ensure_library_folder(&target, &name).await },
                    );
                match receiver.await {
                    Ok(Ok(folder)) => Some(folder),
                    Ok(Err(error)) => {
                        log::info!(
                            "library action=upload-folder result={}",
                            library_error_status(&error)
                        );
                        None
                    }
                    Err(_) => None,
                }
            } else {
                None
            };
            this.update(cx, |this, cx| {
                let active = this.batch_current(&token);
                if submitted {
                    this.finish_submitted_write(&parent, !active, cx);
                }
                if !active {
                    return;
                }
                let batch = this.shared.upload_batch.as_mut().unwrap();
                if batch.record_folder(relative, folder) {
                    log::info!("library action=upload-folder result=ok");
                }
                this.start_next_upload(cx);
            })
            .ok();
        })
        .detach();
    }

    fn lookup_upload_file(&mut self, token: Arc<()>, file: UploadFile, cx: &mut Context<Self>) {
        let name = display_name(&file.path);
        let target = file.target.clone();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            if let Some(conflict) = self.demo_library.conflict(&target.item_id, &name) {
                self.finish_upload_step(token, file, UploadOutcome::Conflict(conflict), cx);
            } else {
                self.perform_upload(token, file, LibraryUpload::Create, cx);
            }
            return;
        }
        let Some(engine) = engine else {
            self.finish_upload_step(
                token,
                file,
                UploadOutcome::Failed(tr("conversation.notice.not_connected")),
                cx,
            );
            return;
        };
        let receiver = runtime::spawn(async move {
            let start = Instant::now();
            let result = engine.library_conflict(&target, &name).await;
            let status = match &result {
                Ok(Some(_)) => "exists".into(),
                Ok(None) => "absent".into(),
                Err(error) => library_error_status(error),
            };
            log::info!(
                "library action=conflict-lookup result={status} elapsed_ms={}",
                start.elapsed().as_millis()
            );
            result
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                if !this.batch_current(&token) {
                    return;
                }
                match result {
                    Ok(Ok(Some(conflict))) => {
                        this.finish_upload_step(token, file, UploadOutcome::Conflict(conflict), cx)
                    }
                    Ok(Ok(None)) => this.perform_upload(token, file, LibraryUpload::Create, cx),
                    Ok(Err(error)) => this.finish_upload_step(
                        token,
                        file,
                        UploadOutcome::Failed(short_error(&error)),
                        cx,
                    ),
                    Err(error) => this.finish_upload_step(
                        token,
                        file,
                        UploadOutcome::Failed(short_error(&error)),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    fn choose_upload(&mut self, replace: bool, cx: &mut Context<Self>) {
        let Some(batch) = self.shared.upload_batch.as_mut() else {
            return;
        };
        let Some((file, prompt)) = batch.prompt.take() else {
            return;
        };
        let UploadPrompt::Conflict(conflict) = prompt else {
            batch.prompt = Some((file, prompt));
            return;
        };
        if replace && !conflict.can_replace() {
            batch.prompt = Some((file, UploadPrompt::Conflict(conflict)));
            return;
        }
        let token = batch.token.clone();
        let decision = if replace {
            LibraryUpload::Replace(conflict)
        } else {
            LibraryUpload::KeepBoth
        };
        self.perform_upload(token, file, decision, cx);
    }

    fn create_missing_upload(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.shared.upload_batch.as_mut() else {
            return;
        };
        let Some((file, prompt)) = batch.prompt.take() else {
            return;
        };
        if !matches!(prompt, UploadPrompt::Missing) {
            batch.prompt = Some((file, prompt));
            return;
        }
        let token = batch.token.clone();
        self.perform_upload(token, file, LibraryUpload::Create, cx);
    }

    fn perform_upload(
        &mut self,
        token: Arc<()>,
        file: UploadFile,
        decision: LibraryUpload,
        cx: &mut Context<Self>,
    ) {
        if !self.batch_current(&token) || self.app.read(cx).mode.read_only {
            return;
        }
        let folder = file.target.clone();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let choice = match &decision {
            LibraryUpload::Create => "create",
            LibraryUpload::KeepBoth => "keep-both",
            LibraryUpload::Replace(_) => "replace",
        };
        let attempt = Arc::new(());
        self.shared.upload_progress = Some(UploadProgress {
            attempt: attempt.clone(),
            percent: 0,
            sent: 0,
            total: 0,
            started: Instant::now(),
        });
        log::info!("library action=upload choice={choice} start");
        cx.notify();
        let (sender, mut progress) = tokio::sync::mpsc::unbounded_channel::<(u8, u64, u64)>();
        let progress_token = token.clone();
        let progress_attempt = attempt;
        cx.spawn(async move |this, cx| {
            while let Some((percent, sent, total)) = progress.recv().await {
                let active = this
                    .update(cx, |this, cx| {
                        if !this.batch_current(&progress_token) {
                            return false;
                        }
                        let Some(state) = this.shared.upload_progress.as_mut() else {
                            return false;
                        };
                        if !Arc::ptr_eq(&state.attempt, &progress_attempt) {
                            return false;
                        }
                        state.percent = percent;
                        state.sent = sent;
                        state.total = total;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let name = display_name(&file.path);
            let source = file.path.clone();
            let root = file.root.clone();
            let read_started = Instant::now();
            let loaded = cx
                .background_executor()
                .spawn(async move { read_library_upload(&source, root.as_deref()) })
                .await;
            let submitted = loaded.is_ok() && !demo && engine.is_some();
            if !this.update(cx, |this, cx| {
                let active = this.batch_current(&token) && !this.app.read(cx).mode.read_only;
                if active && submitted {
                    this.shared.writes.begin(&folder);
                }
                active
            }).unwrap_or(false) { return; }
            let write_folder = folder.clone();
            let outcome = match loaded {
                Err(reason) => {
                    log::info!("library action=upload phase=read result=failed");
                    UploadOutcome::Failed(reason)
                }
                Ok(loaded) if demo => {
                    let result = this.update(cx, |this, _| {
                        if this.demo_library.upload_file(&folder.item_id, &name, loaded.len() as u64, &decision) {
                            UploadOutcome::Done
                        } else if matches!(&decision, LibraryUpload::KeepBoth) {
                            UploadOutcome::Failed(tr("shared_tab.change_failed"))
                        } else if let Some(conflict) = this.demo_library.conflict(&folder.item_id, &name) {
                            UploadOutcome::Conflict(conflict)
                        } else if matches!(decision, LibraryUpload::Replace(_)) {
                            UploadOutcome::Missing
                        } else {
                            UploadOutcome::Failed(tr("shared_tab.change_failed"))
                        }
                    });
                    match result { Ok(outcome) => outcome, Err(_) => return }
                }
                Ok(loaded) => match engine {
                    None => UploadOutcome::Failed(tr("conversation.notice.not_connected")),
                    Some(engine) => {
                        log::info!("library action=upload phase=read result=ok bytes={} elapsed_ms={}", loaded.len(), read_started.elapsed().as_millis());
                        let receiver = runtime::spawn(async move {
                            let started = Instant::now();
                            let result = engine.upload_library_file(&folder, &name, &loaded, &decision, |event| match event {
                                LibraryUploadEvent::Phase(phase) => log::info!("library action=upload phase={phase}"),
                                LibraryUploadEvent::Fragment { start, bytes, status, elapsed_ms } => log::info!(
                                    "library action=upload phase=fragment offset={start} bytes={bytes} status={} elapsed_ms={elapsed_ms}",
                                    status.map(|value| value.to_string()).unwrap_or_else(|| "transport".into())
                                ),
                                LibraryUploadEvent::Progress { sent, total, percent } => {
                                    let _ = sender.send((percent, sent, total));
                                }
                            }).await;
                            log::info!("library action=upload elapsed_ms={}", started.elapsed().as_millis());
                            match result {
                                Ok(_) => UploadOutcome::Done,
                                Err(error) => {
                                    log::info!("library action=upload result={}", library_error_status(&error));
                                    if !matches!(&decision, LibraryUpload::KeepBoth)
                                        && (is_library_upload_conflict(&error) || is_library_upload_missing(&error))
                                    {
                                        match engine.library_conflict(&folder, &name).await {
                                            Ok(Some(conflict)) => {
                                                log::info!("library action=conflict-lookup result=exists");
                                                return UploadOutcome::Conflict(conflict);
                                            }
                                            Ok(None) => {
                                                // A missing file and a missing parent are not the same.
                                                if engine.library_destination(&folder).await.is_ok_and(|actual| actual == folder) {
                                                    log::info!("library action=conflict-lookup result=absent parent=verified");
                                                    return UploadOutcome::Missing;
                                                }
                                                log::info!("library action=conflict-lookup result=parent-unavailable");
                                            }
                                            Err(error) => log::info!("library action=conflict-lookup result={}", library_error_status(&error)),
                                        }
                                    }
                                    UploadOutcome::Failed(short_error(&error))
                                }
                            }
                        });
                        receiver.await.unwrap_or_else(|error| UploadOutcome::Failed(short_error(&error)))
                    }
                },
            };
            this.update(cx, |this, cx| {
                if submitted {
                    let active = this.batch_current(&token);
                    this.finish_submitted_write(&write_folder, !active, cx);
                }
                this.finish_upload_step(token, file, outcome, cx);
            }).ok();
        }).detach();
    }

    fn finish_upload_step(
        &mut self,
        token: Arc<()>,
        file: UploadFile,
        outcome: UploadOutcome,
        cx: &mut Context<Self>,
    ) {
        if !self.batch_current(&token) {
            return;
        }
        self.shared.upload_progress = None;
        match outcome {
            UploadOutcome::Conflict(conflict) => {
                log::info!("library action=upload result=conflict");
                self.shared.upload_batch.as_mut().unwrap().prompt =
                    Some((file, UploadPrompt::Conflict(conflict)));
                cx.notify();
                return;
            }
            UploadOutcome::Missing => {
                self.shared.upload_batch.as_mut().unwrap().prompt =
                    Some((file, UploadPrompt::Missing));
                self.load_library(cx);
                return;
            }
            UploadOutcome::Done => log::info!("library action=upload result=ok"),
            UploadOutcome::Failed(reason) => {
                let failure = tr_with("conversation.shared.not_uploaded", &[("name", &file.label)]);
                self.shared
                    .upload_batch
                    .as_mut()
                    .unwrap()
                    .fail(format!("{failure}: {reason}"));
            }
        }
        self.start_next_upload(cx);
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        DriveEntry, DriveFolder, LibraryNoticeKind, Listing, SharedState, UploadBatch, UploadTask,
        sorted_entries,
    };
    use crate::demo_library::DemoLibrary;

    fn library() -> SharedState {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        SharedState {
            listing: Listing::Ready(sorted_entries(demo.children(&root.id))),
            ..Default::default()
        }
    }

    #[test]
    fn successful_library_retry_clears_only_its_notice() {
        let mut state = library();
        for kind in [
            LibraryNoticeKind::Create,
            LibraryNoticeKind::Rename,
            LibraryNoticeKind::Delete,
            LibraryNoticeKind::Upload,
        ] {
            state.set_library_notice(kind, Some("failed".into()));
            state.set_library_notice(LibraryNoticeKind::Download, None);
            assert_eq!(
                state.notice.as_ref().map(|(_, message)| message.as_str()),
                Some("failed")
            );
            state.set_library_notice(kind, None);
            assert!(state.notice.is_none());
        }
    }

    #[test]
    fn select_all_includes_folders_and_clears_the_selection() {
        let mut state = library();
        let Listing::Ready(entries) = &state.listing else {
            unreachable!()
        };
        let folder = entries.iter().position(DriveEntry::is_folder).unwrap();
        let files = entries.len();
        state.select_file(folder, true);
        state.select_file(usize::MAX, true);
        assert!(state.selected.contains(&folder));
        state.select_all_files(true);
        assert_eq!(state.selected.len(), files);
        assert!(state.selected.contains(&folder));
        state.select_all_files(false);
        assert_eq!(state.selected_links(), None);
    }

    #[test]
    fn changing_selection_invalidates_a_delete_confirmation() {
        let mut state = library();
        state.select_all_files(true);
        state.pending_delete = state.selected_entries();
        assert!(!state.pending_delete.is_empty());
        state.select_file(0, false);
        assert!(state.pending_delete.is_empty());
        state.pending_delete = state.selected_entries();
        state.rename_entry = state.pending_delete.first().cloned();
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        state.delete_cancel = Some(cancelled.clone());
        assert!(state.rename_entry.is_some());
        let folder = state.rename_entry.as_ref().unwrap().folder();
        state.upload_batch = Some(super::UploadBatch {
            token: std::sync::Arc::new(()),
            channel_id: "demo".into(),
            folder,
            remaining: [UploadTask::File {
                path: PathBuf::from("notes.txt"),
                parent: PathBuf::new(),
                root: None,
            }]
            .into(),
            folders: Default::default(),
            prompt: None,
            failed: 0,
            skipped: 0,
            details: Vec::new(),
        });
        assert!(state.upload_busy());
        state.cancel_folder_actions();
        assert!(cancelled.load(std::sync::atomic::Ordering::Relaxed));
        assert!(state.delete_cancel.is_none());
        assert!(state.pending_delete.is_empty());
        assert!(state.rename_entry.is_none());
        assert!(state.upload_batch.is_none());
    }

    #[test]
    fn submitted_writes_survive_reset_and_reconcile_only_the_matching_root() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let a = root.folder();
        let b = DriveFolder {
            drive_id: "other-drive".into(),
            item_id: a.item_id.clone(),
        };
        let mut state = library();
        state.writes.begin(&a);
        state.writes.begin(&a);
        state.writes.begin(&b);
        state.cancel_folder_actions();
        let writes = state.take_pending_writes();
        let mut state = SharedState {
            writes,
            ..SharedState::default()
        };
        assert!(state.writes.pending(&a));
        assert!(state.writes.pending(&b));
        assert!(!state.writes.finish(&a));
        assert!(state.writes.pending(&a));
        assert!(state.writes.finish(&b));
        state.record_detached_completion(&b);
        assert!(state.writes.finish(&a));
        state.record_detached_completion(&a);
        assert!(!state.writes.pending(&a));
        assert!(!state.writes.finish(&a));
        assert!(!state.refresh_needed());
        state.resolve_root(root);
        assert_eq!(state.writes.changes.len(), 1);
        assert!(state.refresh_needed());

        // An unexpectedly busy current folder retains the refresh until idle.
        state.mutation_running = true;
        assert!(!state.refresh_needed());
        state.mutation_running = false;
        assert!(state.refresh_needed());
        state.writes.changes.clear();
        state.record_detached_completion(&b);
        assert!(!state.refresh_needed());
    }

    #[test]
    fn upload_folder_mapping_rejects_aliases_without_losing_the_first_mapping() {
        let root = DriveFolder {
            drive_id: "drive".into(),
            item_id: "root".into(),
        };
        let existing = DriveFolder {
            drive_id: "drive".into(),
            item_id: "existing".into(),
        };
        let mut batch = UploadBatch {
            token: std::sync::Arc::new(()),
            channel_id: "demo".into(),
            folder: root.clone(),
            remaining: Default::default(),
            folders: [(PathBuf::new(), root.clone())].into(),
            prompt: None,
            failed: 0,
            skipped: 0,
            details: Vec::new(),
        };
        assert!(batch.record_folder(PathBuf::from("Docs"), Some(existing.clone())));
        assert!(!batch.record_folder(PathBuf::from("DOCS"), Some(existing.clone())));
        assert!(!batch.record_folder(PathBuf::from("Alias"), Some(root.clone())));
        assert!(!batch.record_folder(PathBuf::from("Missing"), None));
        assert_eq!(batch.folders.get(Path::new("Docs")), Some(&existing));
        assert_eq!(batch.folders.get(Path::new("")), Some(&root));
        assert!(!batch.folders.contains_key(Path::new("DOCS")));
        assert!(!batch.folders.contains_key(Path::new("Alias")));
        assert!(!batch.folders.contains_key(Path::new("Missing")));
        assert_eq!(batch.failed, 3);
        assert_eq!(batch.details.len(), 3);
        assert_eq!(batch.details[0], "DOCS");
        assert_eq!(batch.details[1], "Alias");
        assert_eq!(batch.details[2], "Missing");
    }

    #[test]
    fn cancelling_folder_actions_invalidates_an_upload_scan() {
        let mut state = library();
        state.upload_scan = Some(std::sync::Arc::new(()));
        state.uploads_running = 1;
        assert!(state.upload_busy());
        state.cancel_folder_actions();
        assert!(state.upload_scan.is_none());
        assert_eq!(state.uploads_running, 0);
        assert!(!state.upload_busy());
    }

    #[test]
    fn links_follow_display_order_and_exclude_unchecked_files() {
        let mut state = library();
        let Listing::Ready(entries) = &state.listing else {
            unreachable!()
        };
        let mut files = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_folder());
        let (first, a) = files.next().unwrap();
        let (second, b) = files.next().unwrap();
        let expected = format!("{}\n{}", a.web_url, b.web_url);
        let remaining = b.web_url.clone();
        state.select_file(second, true);
        state.select_file(first, true);
        assert_eq!(state.selected_links(), Some(expected));
        state.select_file(first, false);
        assert_eq!(state.selected_links(), Some(remaining));
    }
}

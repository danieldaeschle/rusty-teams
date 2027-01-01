use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use crate::office_files::OfficeFile;
use app_ui_kit::copied::CopyButton;
use app_ui_kit::spoken::{read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::download_actions::{folder_archive_error_message, try_folder_archive_permit};
use state::folder_archive::{FolderArchiveError, PreparedFolderArchive};
use store::ChannelTabRecord;
use teams_core::{
    AccessLink, AccessLinkScope, AccessLinkType, AccessOrigin, AccessOverviewError,
    AccessPermission, AccessPrincipal, AccessPrincipalKind, AccessRole, DriveEntry, DriveFolder,
    DriveItemVersion, LibraryAccessOverview, PermissionChange, PermissionMutationProof,
    PermissionMutationRefusal, PermissionMutationResult, ShareLinkScope, ShareLinkType,
};

use app_ui_kit::list_cursor::{ListCursor, ListKey};

use super::transfer_picker::{TransferKind, open_transfer_picker};
use super::{ConversationView, MessageScroll};
use crate::active_locale::localized_input;
use crate::app_state::{AppState, Selection};
use crate::backend::Engine;
use crate::channel_files::{
    Crumb, DownloadSource, INITIAL_SHARED_CACHE_LIMIT, LibraryPath, LibrarySort,
    MAX_SHARED_CACHE_LIMIT, MessageFilter, SHARED_CACHE_STEP, SharedCacheWindow, SharedContent,
    SharedItem, file_card, library_file, library_name_matches, library_version,
    shared_cache_window, sorted_entries, visible_library_indices,
};
use crate::documents::open_preferred_in_app;
use crate::downloads::{self, DownloadKey, MAX_BULK_DOWNLOAD_FILES};
use crate::folder_upload::{FileSource, folder_tree};
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::runtime;
use crate::sidebar_model::ChannelKind;
use crate::theme;
use crate::views::attachment_tray::{display_name, read_attachment};
use crate::views::channel_tabs::{
    ADD_TAB_WIDTH, ChannelPane, FOLDED_TABS_WIDTH, TabAction, TabBarActions, TabChanges,
    fallback_tab_link, render_tab_bar, tab_action,
};
use crate::views::chat_pop_out;
use crate::views::chat_tab_dialog::{
    confirm_remove_tab, open_add_tab_dialog, open_rename_tab_dialog,
};
use crate::views::shared_tab::{
    AccessActions, AccessOverviewView, AccessTab, KeyedRows, LibraryView, Listing,
    MESSAGE_ROW_HEIGHT, MessageItemAction, MessageList, MessagesView, ROW_HEIGHT, RowKeys,
    RowPlace, SHARED_CURSOR_TAG, SharedCommand, SharedRun, SharedScope, access_unique_change_role,
    library_rows, render_access_overview, render_library, render_messages,
};
use crate::views::tab_app_dialog::open_tab_picker;
use crate::views::widgets::menu_icon;

const COPY_SHARE_LINK: &str = "share-copy-created-link";
const LIBRARY_KEY: &str = "library";
const NEW_FOLDER_PLACEHOLDER: &str = "conversation.shared.folder_name";
const MAX_SELECTED_ARCHIVE_ROOTS: usize = 50;

struct BulkDeleteCancellation {
    flag: Arc<AtomicBool>,
    engine: Weak<Engine>,
}

impl Drop for BulkDeleteCancellation {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
    }
}

enum AccessPanelState {
    Loading,
    Changing,
    Ready(LibraryAccessOverview),
    Failed(String),
}
#[derive(Clone)]
struct AccessConfirmation {
    index: usize,
    revision: u64,
    change: PermissionChange,
    // Both the panel and callbacks share this unique, one-shot ticket. Only
    // the focus root assigned to this particular modal can consume it.
    focus: Rc<std::cell::RefCell<Option<FocusHandle>>>,
}
impl AccessConfirmation {
    fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.focus, &other.focus)
            && self.index == other.index
            && self.revision == other.revision
            && self.change == other.change
    }
    fn owns_dialog(&self, window: &mut Window, cx: &mut App) -> bool {
        window.has_active_dialog(cx)
            && self
                .focus
                .borrow()
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window) || focus.contains_focused(window, cx))
    }
    fn invalidate(&self) {
        self.focus.borrow_mut().take();
    }
}

struct AccessPanel {
    context: FolderArchiveContext,
    cancelled: Arc<AtomicBool>,
    session_guard: Option<teams_core::SessionEpochGuard>,
    state: AccessPanelState,
    revision: u64,
    confirmation: Option<AccessConfirmation>,
    demo_mutable: Option<usize>,
    notice: Option<String>,
    tab: AccessTab,
    search: Entity<InputState>,
    _search_subscription: Subscription,
}
impl Drop for AccessPanel {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // Keep the focus ticket in the actual dialog callback so the original
        // modal can still be dismissed after a forced org/cover cancellation.
    }
}

// Settlement belongs to the original foreground session, not to the
// transient file panel. No file or recipient information is retained here.
struct AccessSettlement {
    account: store::account::Account,
    store: Weak<store::Store>,
    engine: Weak<Engine>,
    org_epoch: usize,
    guard: teams_core::SessionEpochGuard,
}

impl AccessSettlement {
    fn is_current(&self, state: &crate::app_state::AppState) -> bool {
        state.shown
            && !state.mode.demo
            && state.org_visibility_epoch() == self.org_epoch
            && state.account == self.account
            && self.store.ptr_eq(&Arc::downgrade(&state.store))
            && state
                .engine
                .as_ref()
                .is_some_and(|engine| self.engine.ptr_eq(&Arc::downgrade(engine)))
            && self.guard.is_current()
    }

    fn publish_if_unhandled(
        &self,
        handled: bool,
        result: PermissionMutationResult,
        change: PermissionChange,
        state: &mut crate::app_state::AppState,
        cx: &mut Context<crate::app_state::AppState>,
    ) {
        if !handled && self.is_current(state) {
            state.raise_notice(tr(access_mutation_key(result, change)), None, cx);
        }
    }
}

#[derive(Clone)]
struct FolderArchiveContext {
    conversation: String,
    folder: DriveFolder,
    entry: DriveEntry,
    index: usize,
    generation: u64,
    org_epoch: usize,
    demo: bool,
    engine: Option<Weak<Engine>>,
}

#[derive(Clone)]
struct SelectedArchiveContext {
    conversation: String,
    team_id: String,
    folder: DriveFolder,
    entries: Vec<(usize, DriveEntry)>,
    generation: u64,
    org_epoch: usize,
    demo: bool,
    engine: Option<Weak<Engine>>,
    store: Weak<store::Store>,
    session: Option<teams_core::SessionEpochGuard>,
}

#[derive(Clone)]
enum ArchiveRequestContext {
    Folder(FolderArchiveContext),
    Selected(SelectedArchiveContext),
}

impl ArchiveRequestContext {
    fn conversation(&self) -> &str {
        match self {
            Self::Folder(c) => &c.conversation,
            Self::Selected(c) => &c.conversation,
        }
    }
    fn org_epoch(&self) -> usize {
        match self {
            Self::Folder(c) => c.org_epoch,
            Self::Selected(c) => c.org_epoch,
        }
    }
    fn demo(&self) -> bool {
        match self {
            Self::Folder(c) => c.demo,
            Self::Selected(c) => c.demo,
        }
    }
}

struct PendingFolderArchive {
    flag: Arc<AtomicBool>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    preparation: Option<tokio::task::AbortHandle>,
    selected: Option<SelectedArchiveContext>,
}

impl Drop for PendingFolderArchive {
    fn drop(&mut self) {
        // A confirmed handoff takes the permit and is owned by AppState
        // instead. Before that point, abandoning this view stops read-only
        // preparation and releases the global permit immediately.
        if self.permit.is_some() {
            self.flag.store(true, Ordering::Release);
            if let Some(preparation) = &self.preparation {
                preparation.abort();
            }
        }
    }
}

#[derive(Clone)]
struct BulkDeletePlan {
    conversation: String,
    folder: DriveFolder,
    generation: u64,
    org_epoch: usize,
    files: Vec<DriveEntry>,
    demo: bool,
    engine: Option<Weak<Engine>>,
}

#[derive(Clone)]
struct PendingUploadConflict {
    folder: DriveFolder,
    file_name: String,
    source: UploadSource,
    existing: DriveEntry,
    /// The files picked or dropped together: one answer can stand for all of them.
    batch: Option<u64>,
}

#[derive(Clone)]
enum UploadSource {
    /// Shared: the dialog keeps a copy for each button, and a file can have 250 MB.
    Loaded(Arc<Vec<u8>>),
    InFolder(FileSource),
}

impl UploadSource {
    fn size(&self) -> u64 {
        match self {
            Self::Loaded(bytes) => bytes.len() as u64,
            Self::InFolder(file) => file.size,
        }
    }

    async fn read(&self) -> Result<Arc<Vec<u8>>, String> {
        match self.clone() {
            Self::Loaded(bytes) => Ok(bytes),
            Self::InFolder(file) => tokio::task::spawn_blocking(move || file.read())
                .await
                .map_err(|error| short_error(&error))?
                .map(Arc::new),
        }
    }
}

enum UploadOutcome {
    Done(Result<(), String>),
    Conflict(PendingUploadConflict),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConflictAnswer {
    Skip,
    Copy,
    Replace,
}

/// Local Shared scan only. A pending read is owned by a unique marker and
/// cannot publish into another selection/organization. The last successful
/// window remains usable while a larger read is running or after a failure.
struct MessageCache {
    context: Option<(String, usize)>,
    store: Option<Weak<store::Store>>,
    limit: usize,
    scanned: usize,
    more: bool,
    failed: bool,
    pending: Option<Arc<()>>,
    /// The limit of the window that is shown.
    read_limit: usize,
    /// The pending read is for the window that is already shown.
    rereading: bool,
    dirty: bool,
    expanded_items: Option<Rc<Vec<SharedItem>>>,
    failed_limit: Option<usize>,
    server_history_loading: Option<Arc<()>>,
    server_history_exhausted: bool,
    server_history_failed: bool,
}

impl Default for MessageCache {
    fn default() -> Self {
        Self {
            context: None,
            store: None,
            limit: INITIAL_SHARED_CACHE_LIMIT,
            scanned: 0,
            more: false,
            failed: false,
            pending: None,
            read_limit: 0,
            rereading: false,
            dirty: false,
            expanded_items: None,
            failed_limit: None,
            server_history_loading: None,
            server_history_exhausted: false,
            server_history_failed: false,
        }
    }
}

impl MessageCache {
    fn matches_store(&self, store: &Arc<store::Store>) -> bool {
        self.store
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|previous| Arc::ptr_eq(&previous, store))
    }

    fn invalidate_pending(&mut self) {
        self.pending = None;
        self.rereading = false;
        self.dirty = false;
    }

    fn loading_more(&self) -> bool {
        self.pending.is_some() && !self.rereading
    }

    /// A larger read takes the place of a read of the window that is shown. If it fails, the
    /// window is still read again.
    fn drop_reread(&mut self) {
        if self.rereading {
            self.invalidate_pending();
            self.dirty = true;
        }
    }

    /// A failed extension must not freeze the window that is already visible.
    fn failed_extension(&self) -> Option<usize> {
        self.failed_limit
            .filter(|&limit| self.failed && limit > self.limit)
    }

    fn expandable(&self) -> bool {
        self.can_grow() && self.pending.is_none()
    }

    fn can_grow(&self) -> bool {
        self.more && self.limit < MAX_SHARED_CACHE_LIMIT && !self.failed
    }

    /// Messages past the limit would be loaded and never shown.
    fn wants_server_history(&self) -> bool {
        !self.expandable()
            && !self.server_history_exhausted
            && self.server_history_loading.is_none()
            && self.limit < MAX_SHARED_CACHE_LIMIT
    }

    fn take_server_history(&mut self, loaded: Option<(usize, bool)>) {
        self.server_history_loading = None;
        let Some((count, more)) = loaded else {
            self.server_history_failed = true;
            return;
        };
        // An empty answer can still have moved on: only the server says that nothing is left.
        self.server_history_exhausted = !more;
        if count > 0 {
            self.limit = (self.limit + count.max(SHARED_CACHE_STEP)).min(MAX_SHARED_CACHE_LIMIT);
        }
    }
}

pub(super) struct SharedState {
    scope: SharedScope,
    filter: MessageFilter,
    query: String,
    sort: LibrarySort,
    search: Option<(Entity<InputState>, Subscription)>,
    path: Option<LibraryPath>,
    listing: Listing,
    selected: BTreeSet<usize>,
    generation: u64,
    new_folder_open: bool,
    rename_entry: Option<DriveEntry>,
    mutation_running: Option<u64>,
    bulk_delete_cancel: Option<BulkDeleteCancellation>,
    pending_folder_archive: Option<PendingFolderArchive>,
    access_overview: Option<AccessPanel>,
    bulk_delete_progress: Option<(usize, usize)>,
    uploads_running: usize,
    creations_running: usize,
    upload_conflict_open: bool,
    pending_upload_conflicts: VecDeque<PendingUploadConflict>,
    upload_batches: u64,
    batch_answers: HashMap<u64, ConflictAnswer>,
    pub(super) items: Rc<Vec<SharedItem>>,
    message_generation: u64,
    initial_generation: u64,
    message_cache: MessageCache,
    message_list: MessageList,
    library_scroll: ScrollHandle,
    listed_at: Option<Instant>,
}

/// What the list of files shows. Its cursor starts again when this changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListedFiles {
    conversation_id: Option<String>,
    scope: SharedScope,
    folder: Option<DriveFolder>,
    filter: MessageFilter,
    query: String,
}

/// The keyboard in the files of the "Shared" tab.
pub(super) struct SharedCursor {
    list: ListCursor,
    listed: Option<ListedFiles>,
}

impl SharedCursor {
    pub(super) fn new(cx: &App) -> Self {
        SharedCursor {
            list: ListCursor::new(SHARED_CURSOR_TAG, cx),
            listed: None,
        }
    }
}

impl Default for SharedState {
    fn default() -> Self {
        SharedState {
            scope: SharedScope::Library,
            filter: MessageFilter::All,
            query: String::new(),
            sort: LibrarySort::default(),
            search: None,
            path: None,
            listing: Listing::Loading,
            selected: BTreeSet::new(),
            generation: 0,
            new_folder_open: false,
            rename_entry: None,
            mutation_running: None,
            bulk_delete_cancel: None,
            pending_folder_archive: None,
            access_overview: None,
            bulk_delete_progress: None,
            uploads_running: 0,
            creations_running: 0,
            upload_conflict_open: false,
            pending_upload_conflicts: VecDeque::new(),
            upload_batches: 0,
            batch_answers: HashMap::new(),
            items: Rc::new(Vec::new()),
            message_generation: 0,
            initial_generation: 0,
            message_cache: MessageCache::default(),
            message_list: MessageList::default(),
            library_scroll: ScrollHandle::new(),
            listed_at: None,
        }
    }
}

impl SharedState {
    fn invalidate_library_generation(&mut self) {
        self.pending_folder_archive = None;
        self.access_overview = None;
        self.generation += 1;
    }

    fn owns_folder_archive(&self, flag: &Arc<AtomicBool>) -> bool {
        self.pending_folder_archive
            .as_ref()
            .is_some_and(|pending| Arc::ptr_eq(&pending.flag, flag))
    }

    fn cancel_folder_archive_preparation(&mut self, flag: &Arc<AtomicBool>) {
        if self.owns_folder_archive(flag) {
            self.pending_folder_archive = None;
        }
    }

    fn take_folder_archive_permit(
        &mut self,
        flag: &Arc<AtomicBool>,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        if !self.owns_folder_archive(flag) || flag.load(Ordering::Acquire) {
            return None;
        }
        let mut pending = self.pending_folder_archive.take()?;
        pending.permit.take()
    }

    pub(super) fn cancel_bulk_delete(&mut self) {
        self.bulk_delete_cancel = None;
        self.access_overview = None;
        self.bulk_delete_progress = None;
    }

    pub(super) fn cover_bulk_delete_context(&mut self) {
        self.message_cache.invalidate_pending();
        self.message_list.reset();
        self.message_generation += 1;
        self.initial_generation += 1;
        self.cancel_bulk_delete();
        // An open confirmation may predate the cover even if no batch is
        // running yet. Invalidate its generation without stranding a load.
        if matches!(&self.listing, Listing::Ready(_)) {
            self.invalidate_library_generation();
        }
    }

    fn clear_edit(&mut self) {
        self.new_folder_open = false;
        self.rename_entry = None;
    }

    fn return_from_changed_folder(&mut self, changed: &DriveFolder) -> bool {
        let Some(path) = self.path.as_mut() else {
            return false;
        };
        let Some(index) = path
            .crumbs()
            .iter()
            .position(|crumb| &crumb.folder == changed)
        else {
            return false;
        };
        if index == 0 {
            self.path = None;
        } else {
            path.go_to(index - 1);
        }
        true
    }

    /// Complete only the mutation that owns this marker. A pending root load
    /// may contain pre-mutation data even though the path has not resolved yet.
    fn finish_mutation(
        &mut self,
        operation: u64,
        parent: &DriveFolder,
        changed_folder: Option<&DriveFolder>,
    ) -> bool {
        if self.mutation_running != Some(operation) {
            return false;
        }
        self.mutation_running = None;
        let inside_changed_folder =
            changed_folder.is_some_and(|changed| self.return_from_changed_folder(changed));
        // A background library reload must not discard a filter in Messages.
        if inside_changed_folder && self.scope == SharedScope::Library {
            self.close_search();
        }
        inside_changed_folder
            || self
                .path
                .as_ref()
                .is_none_or(|path| path.current() == parent)
    }

    /// Complete the batch even if the Shared pane is not currently visible.
    /// A matching cached folder (including a different channel alias) needs a
    /// reload; an unresolved root load may contain pre-deletion data.
    fn finish_bulk_delete(&mut self, operation: u64, parent: &DriveFolder) -> bool {
        if self.mutation_running != Some(operation) {
            return false;
        }
        self.cancel_bulk_delete();
        self.mutation_running = None;
        self.path
            .as_ref()
            .is_none_or(|path| path.current() == parent)
    }

    fn visible_indices(&self) -> Vec<usize> {
        match &self.listing {
            Listing::Ready(entries) => visible_library_indices(entries, &self.query, self.sort),
            _ => Vec::new(),
        }
    }

    fn set_query(&mut self, query: String) {
        if query == self.query {
            return;
        }
        self.cancel_bulk_delete();
        self.query = query;
        self.message_list.reset();
        self.message_generation += 1;
        self.selected.clear();
        self.clear_edit();
        // Never invalidate a pending listing just for a local presentation change.
        if matches!(&self.listing, Listing::Ready(_)) {
            self.invalidate_library_generation();
        }
    }

    fn close_search(&mut self) {
        self.search = None;
        // Closing the search only broadens the current listing. Keep a draft
        // in the separate name input; navigation and scope changes clear it.
        if !self.query.is_empty() {
            self.cancel_bulk_delete();
            self.query.clear();
            self.message_list.reset();
            self.message_generation += 1;
            self.selected.clear();
            if matches!(&self.listing, Listing::Ready(_)) {
                self.invalidate_library_generation();
            }
        }
    }

    fn set_sort(&mut self, sort: LibrarySort) {
        if self.sort == sort {
            return;
        }
        self.cancel_bulk_delete();
        self.sort = sort;
        self.clear_edit();
        if matches!(&self.listing, Listing::Ready(_)) {
            self.invalidate_library_generation();
        }
    }

    fn set_items(&mut self, items: Vec<SharedItem>) {
        if *self.items != items {
            self.items = Rc::new(items);
            self.initial_generation += 1;
            if self.message_cache.expanded_items.is_none() {
                self.message_generation += 1;
            }
        }
    }

    fn set_filter(&mut self, filter: MessageFilter) {
        if self.filter != filter {
            self.filter = filter;
            self.message_list.reset();
            self.message_generation += 1;
        }
    }

    fn set_cache_window(&mut self, window: SharedCacheWindow) {
        let changed = self.message_cache.limit != window.scan_limit
            || self.message_cache.scanned != window.scanned_messages
            || self.message_cache.more != window.has_more_cached;
        let failed_extension = self
            .message_cache
            .failed_extension()
            .filter(|&limit| limit > window.scan_limit);
        self.message_cache.limit = window.scan_limit;
        self.message_cache.read_limit = window.scan_limit;
        self.message_cache.scanned = window.scanned_messages;
        self.message_cache.more = window.has_more_cached;
        self.message_cache.failed = failed_extension.is_some();
        self.message_cache.failed_limit = failed_extension;
        if window.scan_limit == INITIAL_SHARED_CACHE_LIMIT {
            self.message_cache.expanded_items = None;
            self.set_items(window.items);
        } else if self.message_cache.expanded_items.as_deref() != Some(&window.items) {
            self.message_cache.expanded_items = Some(Rc::new(window.items));
            self.message_generation += 1;
        }
        if changed {
            self.message_generation += 1;
        }
    }

    fn initial_item(&self, index: usize, generation: u64) -> Option<&SharedItem> {
        (generation == self.initial_generation)
            .then(|| self.items.get(index))
            .flatten()
    }

    fn message_items(&self) -> &[SharedItem] {
        self.message_cache
            .expanded_items
            .as_deref()
            .unwrap_or(&self.items)
    }

    fn message_source(&self) -> Rc<Vec<SharedItem>> {
        self.message_cache
            .expanded_items
            .as_ref()
            .unwrap_or(&self.items)
            .clone()
    }

    fn visible_message_item(&self, index: usize, generation: u64) -> Option<&SharedItem> {
        // Every matching row belongs to the continuous list. Virtualization
        // changes how rows are drawn, not the set of allowable source rows.
        self.message_item(index, generation)
    }

    fn message_item(&self, index: usize, generation: u64) -> Option<&SharedItem> {
        if self.scope != SharedScope::Messages || generation != self.message_generation {
            return None;
        }
        self.message_items()
            .get(index)
            .filter(|item| item.matches_query(self.filter, &self.query))
    }

    fn listed_entry(&self, index: usize, generation: u64) -> Option<&DriveEntry> {
        if generation != self.generation {
            return None;
        }
        let Listing::Ready(entries) = &self.listing else {
            return None;
        };
        entries
            .get(index)
            .filter(|entry| library_name_matches(entry, &self.query))
    }

    fn mutable_entry(&self, index: usize, generation: u64) -> Option<DriveEntry> {
        if generation != self.generation
            || self.mutation_running.is_some()
            || self.uploads_running > 0
            || self.creations_running > 0
        {
            return None;
        }
        let Listing::Ready(entries) = &self.listing else {
            return None;
        };
        let entry = entries.get(index)?;
        let parent = self.path.as_ref()?.current();
        (library_name_matches(entry, &self.query) && entry.can_modify_in(parent))
            .then(|| entry.clone())
    }

    fn cancel_selected_archive(&mut self) {
        if self
            .pending_folder_archive
            .as_ref()
            .is_some_and(|pending| pending.selected.is_some())
        {
            self.pending_folder_archive = None;
        }
    }

    #[cfg(test)]
    fn select_file(&mut self, index: usize, checked: bool) {
        self.select_entry(index, checked, false);
    }

    fn select_entry(&mut self, index: usize, checked: bool, allow_folder: bool) {
        self.cancel_bulk_delete();
        self.cancel_selected_archive();
        let Listing::Ready(entries) = &self.listing else {
            return;
        };
        let parent = self.path.as_ref().map(|path| path.current());
        if checked
            && entries.get(index).is_some_and(|entry| {
                library_name_matches(entry, &self.query)
                    && (!entry.is_folder()
                        || (allow_folder
                            && parent.is_some_and(|folder| entry.can_modify_in(folder))))
            })
        {
            self.selected.insert(index);
        } else {
            self.selected.remove(&index);
        }
    }

    fn select_all_files(&mut self, checked: bool) {
        self.cancel_bulk_delete();
        self.cancel_selected_archive();
        let Listing::Ready(entries) = &self.listing else {
            self.selected.clear();
            return;
        };
        // The header controls files only. A folder is selected explicitly
        // through its own checkbox; Clear removes the whole selection.
        self.selected.retain(|&index| {
            entries
                .get(index)
                .is_some_and(|entry| entry.is_folder() && library_name_matches(entry, &self.query))
        });
        if checked {
            self.selected.extend(
                visible_library_indices(entries, &self.query, self.sort)
                    .into_iter()
                    .filter(|&index| !entries[index].is_folder()),
            );
        }
    }

    fn clear_selection(&mut self) {
        self.cancel_bulk_delete();
        self.cancel_selected_archive();
        self.selected.clear();
    }

    fn selected_archive_entries(
        &self,
        generation: u64,
        demo: bool,
    ) -> Option<Vec<(usize, DriveEntry)>> {
        if !(2..=MAX_SELECTED_ARCHIVE_ROOTS).contains(&self.selected.len()) {
            return None;
        }
        let parent = self.path.as_ref()?.current();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut roots = Vec::with_capacity(self.selected.len());
        for &index in &self.selected {
            let entry = self.listed_entry(index, generation)?;
            if !entry.can_modify_in(parent)
                || !ids.insert(entry.id.as_str())
                || !names.insert(entry.name.to_lowercase())
            {
                return None;
            }
            // The real plan only needs identity/facet/eTag/size. Do not retain
            // preauthenticated URLs, browser links or author data while a
            // read-only scan or picker is outstanding.
            let snapshot = if demo {
                entry.clone()
            } else {
                DriveEntry {
                    drive_id: entry.drive_id.clone(),
                    id: entry.id.clone(),
                    name: entry.name.clone(),
                    size: entry.size,
                    child_count: entry.child_count,
                    parent_item_id: entry.parent_item_id.clone(),
                    e_tag: entry.e_tag.clone(),
                    web_url: String::new(),
                    download_url: None,
                    modified_at: None,
                    modified_by: None,
                    folder_color: None,
                }
            };
            roots.push((index, snapshot));
        }
        roots
            .iter()
            .any(|(_, entry)| entry.is_folder())
            .then_some(roots)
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

    fn selected_files(&self, generation: u64) -> Option<Vec<DriveEntry>> {
        if self.selected.is_empty() || self.selected.len() > MAX_BULK_DOWNLOAD_FILES {
            return None;
        }
        let parent = self.path.as_ref()?.current();
        let mut identities = HashSet::new();
        let mut urls = HashSet::new();
        let mut files = Vec::with_capacity(self.selected.len());
        for index in self
            .visible_indices()
            .into_iter()
            .filter(|index| self.selected.contains(index))
        {
            let entry = self.listed_entry(index, generation)?;
            // This batch is files-only in the currently listed folder, not a
            // recursive or cross-drive download. Fail rather than pick the wrong item.
            if entry.is_folder()
                || entry.drive_id != parent.drive_id
                || entry.parent_item_id.as_deref() != Some(parent.item_id.as_str())
                || entry.drive_id.is_empty()
                || entry.id.is_empty()
                || entry.web_url.trim().is_empty()
                || !identities.insert((entry.drive_id.clone(), entry.id.clone()))
                || !urls.insert(entry.web_url.clone())
            {
                return None;
            }
            files.push(entry.clone());
        }
        (files.len() == self.selected.len()).then_some(files)
    }

    fn selected_mutable_files(&self, generation: u64) -> Option<Vec<DriveEntry>> {
        if self.selected.is_empty() || self.selected.len() > MAX_BULK_DOWNLOAD_FILES {
            return None;
        }
        let mut identities = HashSet::new();
        let mut files = Vec::with_capacity(self.selected.len());
        for index in &self.selected {
            let entry = self.mutable_entry(*index, generation)?;
            if entry.is_folder() || !identities.insert((entry.drive_id.clone(), entry.id.clone())) {
                return None;
            }
            files.push(entry);
        }
        Some(files)
    }

    fn selected_mutable_entries(&self, generation: u64) -> Option<Vec<DriveEntry>> {
        if self.selected.is_empty() || self.selected.len() > MAX_BULK_DOWNLOAD_FILES {
            return None;
        }
        let mut identities = HashSet::new();
        let mut entries = Vec::with_capacity(self.selected.len());
        for index in &self.selected {
            let entry = self.mutable_entry(*index, generation)?;
            if entry.is_folder() || !identities.insert((entry.drive_id.clone(), entry.id.clone())) {
                return None;
            }
            entries.push(entry);
        }
        Some(entries)
    }

    fn selected_copyable_entries(&self, generation: u64) -> Option<Vec<DriveEntry>> {
        if self.selected.is_empty() || self.selected.len() > MAX_BULK_DOWNLOAD_FILES {
            return None;
        }
        let mut identities = HashSet::new();
        let mut entries = Vec::with_capacity(self.selected.len());
        for index in &self.selected {
            let entry = self.listed_entry(*index, generation)?;
            if entry.is_folder()
                || entry.drive_id.is_empty()
                || entry.id.is_empty()
                || !identities.insert((entry.drive_id.clone(), entry.id.clone()))
            {
                return None;
            }
            entries.push(entry.clone());
        }
        Some(entries)
    }

    fn selected_links(&self) -> Option<String> {
        let Listing::Ready(entries) = &self.listing else {
            return None;
        };
        let links = self
            .visible_indices()
            .into_iter()
            .filter(|index| self.selected.contains(index))
            .map(|index| {
                let entry = entries.get(index)?;
                let url = entry.web_url.trim();
                (!entry.is_folder() && !url.is_empty()).then_some(url)
            })
            .collect::<Option<Vec<_>>>()?;
        (!links.is_empty() && links.len() == self.selected.len()).then(|| links.join("\n"))
    }
}

impl ConversationView {
    pub(super) fn channel_id(&self) -> Option<String> {
        match &self.current.as_ref()?.selection {
            Selection::Channel(channel_id) => Some(channel_id.clone()),
            Selection::Chat(_) => None,
        }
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
        self.board.clear();
        self.close_storyline();
        self.tab_links.clear();
        self.shared = SharedState {
            generation: self.shared.generation + 1,
            message_generation: self.shared.message_generation + 1,
            initial_generation: self.shared.initial_generation + 1,
            mutation_running: self.shared.mutation_running,
            uploads_running: self.shared.uploads_running,
            creations_running: self.shared.creations_running,
            ..SharedState::default()
        };
        if self.channel_details_open {
            self.refresh_shared_items(cx);
            self.load_channel_about(cx);
        }
        self.reload_channel_tabs(cx);
    }

    pub(super) fn reload_channel_tabs(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let mut tabs = match self.current.as_ref().map(|current| &current.selection) {
            Some(Selection::Channel(channel_id)) => state.store.channel_tabs(channel_id).ok(),
            Some(Selection::Chat(chat_id)) => state.chat_tabs.get(chat_id).cloned(),
            None => None,
        }
        .unwrap_or_default();
        if let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        {
            let show_storyline = state.can_show_storyline_tab(chat_id);
            #[cfg(not(windows))]
            if show_storyline
                && !tabs.iter().any(|tab| {
                    tab.definition_id
                        .eq_ignore_ascii_case(state::storyline::STORYLINE_APP_ID)
                })
            {
                tabs.push(ChannelTabRecord {
                    tab_id: state::storyline::STORYLINE_APP_ID.to_owned(),
                    name: tr("conversation.tab.storyline"),
                    definition_id: state::storyline::STORYLINE_APP_ID.to_owned(),
                    open_url: None,
                });
            }
            if !show_storyline && self.pane == ChannelPane::Storyline {
                self.select_pane(ChannelPane::Posts, cx);
            }
        }
        if tabs != self.channel_tabs {
            self.channel_tabs = tabs;
            cx.notify();
        }
    }

    /// What the first tab and the line under the channel name call the posts.
    pub(super) fn posts_label(&self, cx: &App) -> String {
        posts_label_of(self.channel_kind(cx))
    }

    /// What the tabs need beside the title. `None` for a chat that can still fold its buttons.
    pub(super) fn tabs_min_width(&self) -> Option<f32> {
        if self.foldable_chat_id().is_some() && !self.header_overflows() {
            return None;
        }
        Some(self.header_fit.folded_tabs_width())
    }

    pub(super) fn render_tab_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.channel_id().filter(|_| self.in_feed())?;
        let available = self.room_for_tabs(window, cx);
        Some(render_tab_bar(
            &self.channel_tabs,
            self.pane,
            &self.posts_label(cx),
            available,
            self.header_fit.record_tabs(),
            &self.tab_bar_actions(cx),
        ))
    }

    /// What the tabs of a chat or channel may take, also keeping the title its room.
    pub(super) fn room_for_tabs(&self, window: &Window, cx: &App) -> f32 {
        let add_width = match self.tabs_to_change(cx) {
            Some(_) => ADD_TAB_WIDTH,
            None => 0.,
        };
        self.header_fit
            .folded_tabs(if self.channel_tabs.is_empty() {
                add_width
            } else {
                add_width + FOLDED_TABS_WIDTH
            });
        if self.tabs_below_title(window, cx) {
            self.header_width(window, cx) - 2. * super::HEADER_PADDING
        } else {
            self.header_fit.tab_room()
        }
    }

    pub(super) fn tab_bar_actions(&self, cx: &mut Context<Self>) -> TabBarActions {
        let (view, tab_view) = (cx.weak_entity(), cx.weak_entity());
        TabBarActions {
            select: Rc::new(move |pane, cx| {
                view.update(cx, |this, cx| this.select_pane(pane, cx)).ok();
            }),
            open: Rc::new(move |index, _, cx| {
                tab_view
                    .update(cx, |this, cx| this.open_channel_tab(index, cx))
                    .ok();
            }),
            changes: self
                .tabs_to_change(cx)
                .map(|conversation_id| self.tab_changes(conversation_id)),
        }
    }

    /// The open chat or channel, when the user can change its tabs.
    pub(super) fn tabs_to_change(&self, cx: &App) -> Option<String> {
        let selection = &self.current.as_ref()?.selection;
        let allowed = self.app.read(cx).can_change_tabs(selection);
        allowed.then(|| selection.conversation_id().to_owned())
    }

    fn tab_changes(&self, conversation_id: String) -> TabChanges {
        let (app, id) = (self.app.clone(), conversation_id.clone());
        let tabs = self.channel_tabs.clone();
        let menu_app = self.app.clone();
        TabChanges {
            add: Rc::new(move |window, cx| open_tab_picker(app.clone(), id.clone(), window, cx)),
            menu: Rc::new(move |popup, index, _, _| match tabs.get(index) {
                Some(tab) if !is_storyline(tab) => {
                    tab_menu(popup, &menu_app, &conversation_id, tab)
                }
                _ => popup,
            }),
        }
    }

    pub(super) fn has_storyline_tab(&self, cx: &App) -> bool {
        cfg!(windows)
            && match self.current.as_ref().map(|current| &current.selection) {
                Some(Selection::Chat(chat_id)) => self.app.read(cx).can_show_storyline_tab(chat_id),
                _ => false,
            }
    }

    /// The tabs beside the title in their order there, counted from 0.
    /// The keyboard stays in the conversation when the message box goes.
    pub fn open_header_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let in_the_box = self.composer.read(cx).has_focus(window, cx);
        self.show_header_tab(index, cx);
        let is_gone = self.shared_active() || self.recap_active() || self.web_tab_active();
        if in_the_box && is_gone {
            self.focus_messages(window, cx);
        }
    }

    fn show_header_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let in_chat = self.in_chat();
        if !in_chat && !self.in_feed() {
            return;
        }
        let mut built_in = vec![ChannelPane::Posts, ChannelPane::Shared];
        if in_chat && self.has_recap_tab(cx) {
            built_in.push(ChannelPane::Recap);
        }
        if in_chat && self.has_board_tab(cx) {
            built_in.push(ChannelPane::Whiteboard);
        }
        if in_chat && self.has_storyline_tab(cx) {
            built_in.push(ChannelPane::Storyline);
        }
        match built_in.get(index) {
            Some(pane) => self.select_pane(*pane, cx),
            None => self.open_channel_tab(index - built_in.len(), cx),
        }
    }

    fn open_channel_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.channel_tabs.get(index).cloned() else {
            return;
        };
        if is_storyline(&tab) {
            self.open_storyline_in_browser(cx);
            return;
        }
        if let Some(url) = &tab.open_url
            && open_preferred_in_app(url, &tab.name, cx)
        {
            return;
        }
        let resolved = self.tab_links.get(&tab.tab_id).map(String::as_str);
        match tab_action(&tab, resolved) {
            TabAction::Browser(url) => app_base::open_link::open_url(cx, &url),
            TabAction::ResolveLink => {
                if let Some(channel_id) = self.channel_id() {
                    self.resolve_tab_link(tab, channel_id, cx);
                }
            }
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
        self.shared.cancel_bulk_delete();
        self.pane = pane;
        self.shared.message_cache.invalidate_pending();
        self.shared.message_list.reset();
        self.shared.message_generation += 1;
        self.shared.initial_generation += 1;
        self.shared.close_search();
        self.shared.selected.clear();
        self.shared.clear_edit();
        if matches!(&self.shared.listing, Listing::Ready(_)) {
            self.shared.invalidate_library_generation();
        }
        if pane == ChannelPane::Shared {
            self.refresh_shared_items(cx);
            if self.in_chat() {
                self.shared.scope = SharedScope::Messages;
            } else if self.shared.path.is_none() {
                self.load_library(cx);
            }
        }
        if pane != ChannelPane::Storyline {
            self.close_storyline();
        }
        self.board.clear();
        if pane == ChannelPane::Recap {
            self.open_recap_pane(cx);
        }
        if pane == ChannelPane::Whiteboard {
            self.open_board_pane(cx);
        }
        if pane == ChannelPane::Storyline {
            self.open_storyline_pane(cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_shared_items(&mut self, cx: &mut Context<Self>) {
        let Some(conversation) = self.conversation_id() else {
            return;
        };
        let (store, epoch, shown) = {
            let state = self.app.read(cx);
            (
                state.store.clone(),
                state.org_visibility_epoch(),
                state.shown,
            )
        };
        if !shown || self.covered {
            return;
        }
        let context = (conversation.clone(), epoch);
        if self.shared.message_cache.context.as_ref() != Some(&context)
            || !self.shared.message_cache.matches_store(&store)
        {
            self.shared.message_cache = MessageCache {
                context: Some(context),
                store: Some(Arc::downgrade(&store)),
                ..Default::default()
            };
            self.shared.set_items(Vec::new());
            self.shared.message_list.reset();
            self.shared.message_generation += 1;
            self.shared.initial_generation += 1;
        }
        let limit = self.shared.message_cache.limit;
        let messages_visible = self.shared_active() && self.shared.scope == SharedScope::Messages;
        if limit == INITIAL_SHARED_CACHE_LIMIT {
            if self.shared.message_cache.failed
                && self.shared.message_cache.failed_extension().is_none()
                && messages_visible
            {
                return;
            }
            if self.shared.message_cache.pending.is_some() {
                self.shared.message_cache.dirty = true;
                return;
            }
            // Keep the existing immediate initial window for recap/details.
            match shared_cache_window(&store, &conversation, limit) {
                Ok(window) => self.shared.set_cache_window(window),
                Err(_) => {
                    self.shared.message_cache.failed = true;
                    self.shared.message_cache.failed_limit = Some(
                        self.shared
                            .message_cache
                            .failed_limit
                            .unwrap_or(limit)
                            .max(limit),
                    );
                }
            }
            cx.notify();
            return;
        }
        // Recap and the details flyout retain the original independent
        // initial cache. An expanded Shared scan never replaces their rows.
        if self.recap_active() || self.channel_details_open {
            if let Ok(window) =
                shared_cache_window(&store, &conversation, INITIAL_SHARED_CACHE_LIMIT)
            {
                self.shared.set_items(window.items);
            }
            cx.notify();
        }
        if !messages_visible
            || (self.shared.message_cache.failed
                && self.shared.message_cache.failed_extension().is_none())
        {
            return;
        }
        if self.shared.message_cache.pending.is_some() {
            self.shared.message_cache.dirty = true;
            return;
        }
        self.read_expanded_shared_cache(limit, cx);
    }

    /// Re-entering the visible organization/view without a Messages event
    /// must repopulate its initial cache. Never silently expand a new context.
    pub(super) fn refresh_shared_after_visibility_change(&mut self, cx: &mut Context<Self>) {
        if self.covered
            || (!self.shared_active() && !self.recap_active() && !self.channel_details_open)
        {
            return;
        }
        let state = self.app.read(cx);
        if !state.shown {
            return;
        }
        if !self.initial_message_cache_current(cx) {
            self.refresh_shared_items(cx);
        }
    }

    fn read_expanded_shared_cache(&mut self, limit: usize, cx: &mut Context<Self>) {
        if self.shared.message_cache.pending.is_some() {
            return;
        }
        let Some((conversation, epoch)) = self.shared.message_cache.context.clone() else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        let marker = Arc::new(());
        self.shared.message_cache.pending = Some(marker.clone());
        self.shared.message_cache.rereading = limit == self.shared.message_cache.read_limit;
        // Preserve the explicit retry target while refreshing the successful
        // window. A retry of that target, or a new context, clears it instead.
        if self
            .shared
            .message_cache
            .failed_extension()
            .is_none_or(|failed| limit >= failed)
        {
            self.shared.message_cache.failed = false;
            self.shared.message_cache.failed_limit = None;
        }
        cx.notify();
        let scanned_store = store.clone();
        let scanned_conversation = conversation.clone();
        let work = cx.background_executor().spawn(async move {
            shared_cache_window(&scanned_store, &scanned_conversation, limit)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                if !this
                    .shared
                    .message_cache
                    .pending
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &marker))
                {
                    return;
                }
                let dirty = this.shared.message_cache.dirty;
                this.shared.message_cache.invalidate_pending();
                let state = this.app.read(cx);
                let current = state.shown
                    && !this.covered
                    && state.org_visibility_epoch() == epoch
                    && Arc::ptr_eq(&state.store, &store)
                    && this.shared.message_cache.matches_store(&state.store)
                    && this.conversation_id().as_deref() == Some(conversation.as_str())
                    && this.shared.message_cache.context.as_ref() == Some(&(conversation, epoch));
                if !current {
                    return;
                }
                match result {
                    Ok(window) => {
                        this.shared.set_cache_window(window);
                        if dirty {
                            this.refresh_shared_items(cx);
                        }
                    }
                    Err(_) => {
                        this.shared.message_cache.failed = true;
                        this.shared.message_cache.failed_limit = Some(
                            this.shared
                                .message_cache
                                .failed_limit
                                .unwrap_or(limit)
                                .max(limit),
                        );
                        if dirty && limit > this.shared.message_cache.limit {
                            this.refresh_shared_items(cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn initial_message_cache_current(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        state.shown
            && !self.covered
            && self.shared.message_cache.matches_store(&state.store)
            && self
                .shared
                .message_cache
                .context
                .as_ref()
                .is_some_and(|(conversation, epoch)| {
                    *epoch == state.org_visibility_epoch()
                        && self.conversation_id().as_deref() == Some(conversation.as_str())
                })
    }

    pub(super) fn initial_shared_items(&self, cx: &App) -> &[SharedItem] {
        if self.initial_message_cache_current(cx) {
            &self.shared.items
        } else {
            &[]
        }
    }

    pub(super) fn initial_shared_generation(&self) -> u64 {
        self.shared.initial_generation
    }

    fn current_message_cache(&self, cx: &App) -> bool {
        self.shared_active()
            && self.shared.scope == SharedScope::Messages
            && self.initial_message_cache_current(cx)
    }

    // Existing message navigation keys also scroll the focused Shared
    // attachments list. Never route them to a hidden conversation or library.
    pub(super) fn scroll_shared_messages(
        &mut self,
        scroll: MessageScroll,
        page_overlap: Pixels,
        cx: &mut Context<Self>,
    ) {
        if !self.current_message_cache(cx) {
            return;
        }
        if self.new_messages.read_aloud {
            scroll_all_rows(
                &self.shared.message_list.spoken_scroll,
                scroll,
                page_overlap,
            );
            cx.notify();
            return;
        }
        let list = self.shared.message_list.scroll();
        if list.item_count() == 0 {
            return;
        }
        let step = (list.viewport_bounds().size.height - page_overlap).max(px(0.));
        match scroll {
            MessageScroll::PageUp => list.scroll_by(-step),
            MessageScroll::PageDown => list.scroll_by(step),
            MessageScroll::Top => list.scroll_to(ListOffset::default()),
            MessageScroll::Bottom => list.scroll_to_end(),
        }
        cx.notify();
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

    fn download_library_version(
        &mut self,
        entry: &DriveEntry,
        earlier: Option<&DriveItemVersion>,
        cx: &mut Context<Self>,
    ) {
        if self.access_overview_active(cx) {
            return;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let Some(version) = earlier else {
            self.download_library_entry(&conversation_id, entry, cx);
            return;
        };
        let (card, file) = library_version(entry, version);
        let key = format!("{LIBRARY_KEY}/{}", version.id);
        self.activate_file(
            &conversation_id,
            &key,
            card,
            DownloadSource::Library(file),
            cx,
        );
    }

    fn current_library_generation(&self, generation: u64) -> bool {
        self.shared.scope == SharedScope::Library
            && self.shared_active()
            && generation == self.shared.generation
    }

    fn library_entry(&self, index: usize, generation: u64) -> Option<DriveEntry> {
        if !self.current_library_generation(generation) {
            return None;
        }
        self.shared.listed_entry(index, generation).cloned()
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

    fn listed_files(&self) -> ListedFiles {
        ListedFiles {
            conversation_id: self.conversation_id(),
            scope: self.shared.scope,
            folder: self.shared.path.as_ref().map(|path| path.current().clone()),
            filter: self.shared.filter,
            query: self.shared.query.clone(),
        }
    }

    fn shared_rows(&self) -> KeyedRows {
        match (self.shared.scope, &self.shared.listing) {
            (SharedScope::Library, Listing::Ready(entries)) => {
                library_rows(entries, &self.shared.query, self.shared.sort)
            }
            (SharedScope::Library, _) => Rc::default(),
            (SharedScope::Messages, _) => self.shared.message_list.keyed_rows(),
        }
    }

    /// Gives the plain list that has to move to the row with the cursor.
    fn follow_shared_cursor(&mut self, rows: &KeyedRows, window: &Window) -> Option<ScrollHandle> {
        let listed = Some(self.listed_files());
        if self.shared_cursor.listed != listed {
            self.shared_cursor.listed = listed;
            self.shared_cursor.list.reset();
            self.shared.library_scroll.set_offset(Point::default());
        }
        let is_library = self.shared.scope == SharedScope::Library;
        if is_library && !matches!(self.shared.listing, Listing::Ready(_)) {
            self.shared_cursor.list.wait_for_rows();
            return None;
        }
        let place = self.shared_cursor.list.follow_row(rows, window)?;
        let messages = &self.shared.message_list;
        let plain_list = match self.shared.scope {
            SharedScope::Library => &self.shared.library_scroll,
            SharedScope::Messages if self.new_messages.read_aloud => &messages.spoken_scroll,
            SharedScope::Messages => {
                messages.reveal(*place);
                return None;
            }
        };
        if rows.first().is_some_and(|(_, first)| first == place) {
            // With the heading above it.
            plain_list.set_offset(Point::default());
        }
        Some(plain_list.clone())
    }

    fn shared_row_keys(
        &mut self,
        rows: &KeyedRows,
        window: &Window,
        cx: &Context<Self>,
    ) -> RowKeys {
        let plain_list = self.follow_shared_cursor(rows, window);
        let view = cx.weak_entity();
        let on_key = cx.listener(Self::on_shared_key);
        let on_mouse_down = cx.listener(Self::on_mouse_down_in_files);
        let marks = self.shared_cursor.list.marks(rows, window);
        RowKeys {
            marks: match plain_list {
                Some(scroll) => marks.reveal_in(&scroll),
                None => marks,
            },
            go_to: Rc::new(move |row, cx| {
                view.update(cx, |this, _| this.shared_cursor.list.go_to(row))
                    .ok();
            }),
            on_key: Rc::new(on_key),
            on_mouse_down: Rc::new(on_mouse_down),
        }
    }

    /// The keyboard leaves a field above the files, or a control in another row.
    fn on_mouse_down_in_files(
        &mut self,
        _: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.shared_cursor.list.has_focus(window) {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// For a field or panel that goes: after a key the files go on at the cursor.
    fn return_to_files(&self, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.shared_cursor.list;
        if list.has_row() && window.last_input_was_keyboard() {
            list.focus(window, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn on_shared_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.shared_rows();
        let Some(key) = self.shared_cursor.list.key(event, &rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(pressed) = key
            && let Some((_, place)) = rows.iter().find(|(row, _)| *row == pressed)
        {
            self.run_shared(self.open_command(*place), window, cx);
        }
    }

    fn open_command(&self, place: RowPlace) -> SharedCommand {
        match self.shared.scope {
            SharedScope::Library => SharedCommand::Open(place.source, self.shared.generation),
            SharedScope::Messages => SharedCommand::MessageItem(
                place.source,
                self.shared.message_generation,
                MessageItemAction::Open,
            ),
        }
    }

    /// Home, End and the page keys move the cursor of the files, or scroll the messages.
    pub(super) fn on_scroll_key(
        &mut self,
        scroll: MessageScroll,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared_active() && self.shared_cursor.list.has_focus(window) {
            self.move_shared_cursor(scroll, cx);
        } else {
            self.scroll_messages(scroll, cx);
        }
    }

    fn move_shared_cursor(&mut self, scroll: MessageScroll, cx: &mut Context<Self>) {
        let by = match scroll {
            MessageScroll::PageUp => -self.shared_files_in_view(),
            MessageScroll::PageDown => self.shared_files_in_view(),
            MessageScroll::Top => isize::MIN,
            MessageScroll::Bottom => isize::MAX,
        };
        let rows = self.shared_rows();
        self.shared_cursor.list.move_by(&rows, by);
        cx.notify();
    }

    fn shared_files_in_view(&self) -> isize {
        let messages = &self.shared.message_list;
        let (list, row_height) = match self.shared.scope {
            SharedScope::Library => (self.shared.library_scroll.bounds(), ROW_HEIGHT),
            SharedScope::Messages if self.new_messages.read_aloud => {
                (messages.spoken_scroll.bounds(), MESSAGE_ROW_HEIGHT)
            }
            SharedScope::Messages => (messages.scroll().viewport_bounds(), MESSAGE_ROW_HEIGHT),
        };
        ((f32::from(list.size.height) / row_height) as isize).max(1)
    }

    /// The keys of this frame were made before its files were known.
    fn draw_again_for_new_files(&self, known: &KeyedRows, window: &Window, cx: &mut Context<Self>) {
        // Without messages each frame has a new empty list.
        let is_old = *known != self.shared.message_list.keyed_rows();
        if is_old && self.shared_cursor.list.has_focus(window) {
            let view = cx.entity_id();
            cx.defer(move |cx| cx.notify(view));
        }
    }

    pub(super) fn render_shared(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.shared_rows();
        let keys = self.shared_row_keys(&rows, window, cx);
        let view = cx.weak_entity();
        let run: SharedRun = Rc::new(move |command, window, cx| {
            view.update(cx, |this, cx| this.run_shared(command, window, cx))
                .ok();
        });
        let state = self.app.read(cx);
        let downloads = &state.downloads;
        if let Some(panel) = self
            .shared
            .access_overview
            .as_ref()
            .filter(|panel| self.access_panel_current(panel, cx))
        {
            let view = match &panel.state {
                AccessPanelState::Loading | AccessPanelState::Changing => {
                    AccessOverviewView::Loading
                }
                AccessPanelState::Ready(overview) => AccessOverviewView::Ready(overview),
                AccessPanelState::Failed(message) => AccessOverviewView::Failed(message),
            };
            let view_entity = cx.weak_entity();
            let panel_flag = panel.cancelled.clone();
            let panel_run: SharedRun = Rc::new(move |command, window, cx| {
                view_entity
                    .update(cx, |this, cx| {
                        this.run_access_panel(&panel_flag, command, window, cx)
                    })
                    .ok();
            });
            return render_access_overview(
                &panel.context.entry,
                panel.context.demo,
                view,
                panel.tab,
                &panel.search,
                panel.search.read(cx).value().as_ref(),
                !panel.context.demo
                    && access_sharepoint_url(&panel.context.entry.web_url).is_some(),
                AccessActions {
                    writable: self.access_mutation_ready(cx),
                    changing: matches!(panel.state, AccessPanelState::Changing),
                    demo_mutable: panel.demo_mutable,
                    revision: panel.revision,
                    notice: panel.notice.as_deref(),
                },
                &panel_run,
            );
        }
        match self.shared.scope {
            SharedScope::Library => {
                let status = self
                    .shared
                    .bulk_delete_progress
                    .map(|(count, total)| {
                        tr_with(
                            "shared_tab.bulk_delete_result",
                            &[("count", &count.to_string()), ("total", &total.to_string())],
                        )
                    })
                    .or_else(|| {
                        (self.shared.uploads_running > 0).then(|| {
                            crate::i18n::tr_with(
                                "conversation.notice.uploading",
                                &[("count", &self.shared.uploads_running.to_string())],
                            )
                        })
                    });
                render_library(
                    LibraryView {
                        keys,
                        rows,
                        scroll: &self.shared.library_scroll,
                        path: self.shared.path.as_ref(),
                        listing: &self.shared.listing,
                        selected: &self.shared.selected,
                        bulk_delete_operation: self
                            .shared
                            .bulk_delete_cancel
                            .as_ref()
                            .and(self.shared.mutation_running),
                        can_move_selected: self.library_mutation_allowed(cx)
                            && self
                                .shared
                                .selected_mutable_entries(self.shared.generation)
                                .is_some(),
                        can_copy_selected: self.library_mutation_allowed(cx)
                            && self
                                .shared
                                .selected_copyable_entries(self.shared.generation)
                                .is_some(),
                        can_delete_selected: self.library_mutation_allowed(cx)
                            && self
                                .shared
                                .selected_mutable_files(self.shared.generation)
                                .is_some(),
                        access_overview_available: state.mode.demo
                            || state
                                .engine
                                .as_ref()
                                .is_some_and(|engine| engine.can_attempt_access_overview()),
                        folder_archive_available: state.mode.demo
                            || state
                                .engine
                                .as_ref()
                                .is_some_and(|engine| engine.can_attempt_folder_download()),
                        can_download_selected: self
                            .shared
                            .selected_files(self.shared.generation)
                            .is_some(),
                        selected_archive_available: self.selected_archive_available(cx),
                        preparing_selected_archive: self.selected_archive_active(cx),
                        can_download_selected_archive: self.selected_archive_available(cx)
                            && self
                                .shared
                                .selected_archive_entries(self.shared.generation, state.mode.demo)
                                .is_some(),

                        query: &self.shared.query,
                        sort: self.shared.sort,
                        search: self.shared.search.as_ref().map(|(input, _)| input),
                        new_folder: self
                            .new_folder_input
                            .as_ref()
                            .filter(|_| self.shared.new_folder_open),
                        renaming: self.shared.rename_entry.is_some(),
                        writable: self.library_mutation_allowed(cx),
                        can_write: !state.mode.read_only && self.shared.mutation_running.is_none(),
                        generation: self.shared.generation,
                        status: status.as_deref(),
                        download_states: self.library_download_states(downloads),
                    },
                    &run,
                )
            }
            SharedScope::Messages => {
                let current = self.current_message_cache(cx);
                let read_aloud = self.new_messages.read_aloud;
                let cache = &self.shared.message_cache;
                // A reader hears of loading only when it brings more, not at each new message.
                let cache_loading = cache.loading_more() || (cache.rereading && !read_aloud);
                let conversation = self.conversation_id().unwrap_or_default();
                let app = self.app.clone();
                let page = render_messages(
                    MessagesView {
                        keys,
                        items: if current {
                            self.shared.message_source()
                        } else {
                            Rc::new(Vec::new())
                        },
                        generation: self.shared.message_generation,
                        read_aloud,
                        filter: self.shared.filter,
                        query: &self.shared.query,
                        search: self.shared.search.as_ref().map(|(input, _)| input),
                        download: Rc::new(move |item, cx| {
                            let SharedContent::File(card) = &item.content else {
                                return None;
                            };
                            let key =
                                DownloadKey::new(&conversation, &item.message_id, &card.open_url);
                            crate::views::shared_tab::download_label(
                                app.read(cx).downloads.state(&key),
                            )
                        }),
                        has_library: !self.in_chat(),
                        can_upload: self.can_upload_to_chat(cx),
                        can_add_tab: self.tabs_to_change(cx).is_some(),
                        uploading: self.chat_upload_running,
                        list: &self.shared.message_list,
                        cache_can_expand: current && cache.can_grow() && !cache_loading,
                        cache_loading: current && cache_loading,
                        cache_failed: current && cache.failed && !cache_loading,
                        server_can_load_older: self.can_load_older_shared_history(cx),
                        server_loading: current
                            && self.shared.message_cache.server_history_loading.is_some(),
                        server_failed: current && self.shared.message_cache.server_history_failed,
                    },
                    &run,
                    cx,
                );
                self.draw_again_for_new_files(&rows, window, cx);
                page
            }
        }
    }

    fn run_access_panel(
        &mut self,
        flag: &Arc<AtomicBool>,
        command: SharedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.shared.access_overview.as_ref().is_some_and(|panel| {
            Arc::ptr_eq(flag, &panel.cancelled) && self.access_panel_current(panel, cx)
        }) {
            return;
        }
        match command {
            SharedCommand::AccessChange(index, revision, change) => {
                self.request_access_change(flag, index, revision, change, window, cx);
            }
            SharedCommand::CloseAccessOverview
            | SharedCommand::AccessTab(_)
            | SharedCommand::OpenAccessInSharePoint => {
                if !window.has_active_dialog(cx) {
                    self.run_shared(command, window, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn run_shared(
        &mut self,
        command: SharedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.shared.access_overview.as_ref() {
            if self.access_panel_current(panel, cx) {
                // The access panel replaces the visible library row actions.
                // A late command from a hidden menu must not act on the row.
                if !matches!(
                    command,
                    SharedCommand::CloseAccessOverview
                        | SharedCommand::AccessTab(_)
                        | SharedCommand::OpenAccessInSharePoint
                ) {
                    return;
                }
            } else {
                // render_shared already falls back to the library when the
                // original context is stale; don't let its stored panel
                // suppress commands from the now-visible library.
                self.shared.access_overview = None;
                cx.notify();
            }
        }
        let conversation_id = self.conversation_id().unwrap_or_default();
        match command {
            SharedCommand::Scope(scope) => {
                if self.shared.scope != scope {
                    self.shared.cancel_bulk_delete();
                    self.shared.message_cache.invalidate_pending();
                    self.shared.message_list.reset();
                    self.shared.message_generation += 1;
                    self.shared.close_search();
                    self.shared.selected.clear();
                    self.shared.clear_edit();
                    if matches!(&self.shared.listing, Listing::Ready(_)) {
                        self.shared.invalidate_library_generation();
                    }
                }
                self.shared.scope = scope;
                if scope == SharedScope::Messages {
                    self.refresh_shared_items(cx);
                }
                cx.notify();
            }
            SharedCommand::ExpandMessageCache(generation) => {
                if self.current_message_cache(cx)
                    && generation == self.shared.message_generation
                    && self.shared.message_cache.can_grow()
                    && !self.shared.message_cache.loading_more()
                {
                    self.shared.message_cache.drop_reread();
                    let limit = (self.shared.message_cache.limit + SHARED_CACHE_STEP)
                        .min(MAX_SHARED_CACHE_LIMIT);
                    self.read_expanded_shared_cache(limit, cx);
                }
            }
            SharedCommand::RetryMessageCache(generation) => {
                if self.current_message_cache(cx)
                    && generation == self.shared.message_generation
                    && !self.shared.message_cache.loading_more()
                    && self.shared.message_cache.failed
                {
                    self.shared.message_cache.drop_reread();
                    let failed = self
                        .shared
                        .message_cache
                        .failed_limit
                        .unwrap_or(self.shared.message_cache.limit);
                    if failed > INITIAL_SHARED_CACHE_LIMIT {
                        self.read_expanded_shared_cache(failed, cx);
                    } else {
                        self.shared.message_cache.failed = false;
                        self.refresh_shared_items(cx);
                    }
                }
            }
            SharedCommand::LoadOlderHistory(generation) => {
                self.load_older_shared_history(generation, cx);
            }
            SharedCommand::Filter(filter) => {
                self.shared.set_filter(filter);
                cx.notify();
            }
            SharedCommand::ToggleSearch => self.toggle_shared_search(window, cx),
            SharedCommand::UploadToChat => self.pick_files_for_chat(window, cx),
            SharedCommand::Sort(field) => {
                self.shared.set_sort(self.shared.sort.select(field));
                cx.notify();
            }
            SharedCommand::SortDirection(descending) => {
                self.shared.set_sort(LibrarySort {
                    descending,
                    ..self.shared.sort
                });
                cx.notify();
            }
            SharedCommand::Crumb(index, by_keyboard) => {
                // The pressed folder becomes the heading, and a field of this page goes.
                match by_keyboard {
                    true => self.shared_cursor.list.focus(window, cx),
                    false => window.focus(&self.focus_handle, cx),
                }
                self.shared.close_search();
                if let Some(path) = self.shared.path.as_mut() {
                    path.go_to(index);
                }
                self.shared.new_folder_open = false;
                self.load_library(cx);
            }
            SharedCommand::SelectFile(index, checked, generation) => {
                if !self.current_library_generation(generation) {
                    return;
                }
                let folders = self.selected_archive_available(cx);
                self.shared.select_entry(index, checked, folders);
                cx.notify();
            }
            SharedCommand::SelectAllFiles(checked, generation) => {
                if !self.current_library_generation(generation) {
                    return;
                }
                self.shared.select_all_files(checked);
                cx.notify();
            }
            SharedCommand::ClearSelection(generation) => {
                if self.current_library_generation(generation) {
                    self.shared.clear_selection();
                    cx.notify();
                }
            }
            SharedCommand::DownloadSelectedArchive(generation) => {
                if !window.has_active_dialog(cx) {
                    self.download_selected_archive(generation, cx);
                }
            }
            SharedCommand::CopySelectedLinks(generation) => {
                if !self.current_library_generation(generation) {
                    return;
                }
                if let Some(links) = self.shared.selected_links() {
                    cx.write_to_clipboard(ClipboardItem::new_string(links));
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(tr("common.copied"), None, cx)
                    });
                }
            }
            SharedCommand::DownloadSelected(generation) => {
                self.download_selected(generation, cx);
            }
            SharedCommand::MoveSelected(generation) => {
                if self.library_mutation_allowed(cx)
                    && let Some(entries) = self.shared.selected_mutable_entries(generation)
                {
                    self.open_transfer_dialog(TransferKind::Move, entries, window, cx);
                }
            }
            SharedCommand::CopySelected(generation) => {
                if self.library_mutation_allowed(cx)
                    && let Some(entries) = self.shared.selected_copyable_entries(generation)
                {
                    self.open_transfer_dialog(TransferKind::Copy, entries, window, cx);
                }
            }
            SharedCommand::DeleteSelected(generation) => {
                if let Some(plan) = self.bulk_delete_plan(generation, cx) {
                    self.close_new_folder(cx);
                    confirm_bulk_delete(cx.entity(), plan, window, cx);
                }
            }
            SharedCommand::CancelBulkDelete(operation) => {
                if self.shared.mutation_running == Some(operation) {
                    self.shared.cancel_bulk_delete();
                    cx.notify();
                }
            }
            SharedCommand::Open(index, generation) => {
                let Some(entry) = self.library_entry(index, generation) else {
                    return;
                };
                if entry.is_folder() {
                    self.shared.close_search();
                    if let Some(path) = self.shared.path.as_mut() {
                        path.enter(&entry);
                    }
                    self.shared.new_folder_open = false;
                    self.load_library(cx);
                } else {
                    let card = file_card(&entry);
                    let source = DownloadSource::Library(library_file(
                        &entry,
                        self.shared.listed_at,
                        Instant::now(),
                    ));
                    if !open_preferred_in_app(&card.open_url, &card.name, cx)
                        && !self.preview_file(card.clone(), source.clone(), LIBRARY_KEY, window, cx)
                    {
                        self.activate_file(&conversation_id, LIBRARY_KEY, card, source, cx);
                    }
                }
            }
            SharedCommand::OpenInBrowser(index, generation) => {
                if let Some(entry) = self.library_entry(index, generation) {
                    app_base::open_link::open_url(cx, &entry.web_url);
                }
            }
            SharedCommand::Download(index, generation) => {
                if let Some(entry) = self.library_entry(index, generation) {
                    self.download_library_entry(&conversation_id, &entry, cx);
                }
            }
            SharedCommand::VersionHistory(index, generation) => {
                self.open_version_history(index, generation, window, cx);
            }
            SharedCommand::Share(index, generation) => {
                let _ = self.open_share_dialog(index, generation, window, cx);
            }
            SharedCommand::DownloadFolder(index, generation) => {
                self.download_folder_archive(index, generation, cx);
            }
            SharedCommand::AccessOverview(index, generation) => {
                if !window.has_active_dialog(cx) {
                    self.open_access_overview(index, generation, window, cx);
                }
            }
            SharedCommand::CloseAccessOverview => {
                if self.access_change_in_flight(cx) {
                    return;
                }
                self.shared.access_overview = None;
                self.return_to_files(window, cx);
                cx.notify();
            }
            SharedCommand::AccessTab(tab) => {
                if self.access_overview_active(cx) {
                    if let Some(panel) = self.shared.access_overview.as_mut() {
                        panel.tab = tab;
                    }
                    cx.notify();
                }
            }
            SharedCommand::OpenAccessInSharePoint => {
                if !self.access_change_in_flight(cx) && self.access_overview_active(cx) {
                    if let Some(panel) = self
                        .shared
                        .access_overview
                        .as_ref()
                        .filter(|panel| !panel.context.demo)
                    {
                        if let Some(url) = access_sharepoint_url(&panel.context.entry.web_url) {
                            app_base::open_link::open_url(cx, &url);
                        }
                    }
                }
            }
            // Only the original panel-run closure admits a permission action.
            SharedCommand::AccessChange(..) => {}
            SharedCommand::CopyLink(index, generation) => {
                if let Some(entry) = self.library_entry(index, generation) {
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
                if self.library_mutation_allowed(cx)
                    && let Some(entry) = self.shared.mutable_entry(index, generation)
                {
                    self.open_name_input(Some(entry), window, cx);
                }
            }
            SharedCommand::Move(index, generation) => {
                if self.library_mutation_allowed(cx)
                    && let Some(entry) = self.shared.mutable_entry(index, generation)
                {
                    self.open_transfer_dialog(TransferKind::Move, vec![entry], window, cx);
                }
            }
            SharedCommand::Copy(index, generation) => {
                if self.library_mutation_allowed(cx)
                    && let Some(entry) = self.library_entry(index, generation)
                    && !entry.drive_id.is_empty()
                    && !entry.id.is_empty()
                {
                    self.open_transfer_dialog(TransferKind::Copy, vec![entry], window, cx);
                }
            }
            SharedCommand::FolderColor(index, generation, color) => {
                if self.library_mutation_allowed(cx)
                    && let Some(entry) = self.shared.mutable_entry(index, generation)
                    && entry.folder_color != Some(color)
                {
                    self.change_library_item(entry, LibraryChange::Color(color), cx);
                }
            }
            SharedCommand::Delete(index, generation) => {
                if self.library_mutation_allowed(cx)
                    && let Some(entry) = self.shared.mutable_entry(index, generation)
                {
                    self.close_new_folder(cx);
                    confirm_delete(cx.entity(), entry, window, cx);
                }
            }
            SharedCommand::Retry => self.load_library(cx),
            SharedCommand::ToggleNewFolder => {
                if !window.has_active_dialog(cx) {
                    self.toggle_new_folder(window, cx);
                }
            }
            SharedCommand::NewDocument(kind) => {
                if !window.has_active_dialog(cx) {
                    self.create_library_document(kind, window, cx);
                }
            }
            SharedCommand::NewLink => {
                if !window.has_active_dialog(cx) {
                    self.ask_for_library_link(window, cx);
                }
            }
            SharedCommand::UploadFiles => self.pick_upload(false, window, cx),
            SharedCommand::UploadFolder => self.pick_upload(true, window, cx),
            SharedCommand::OpenSharePoint => {
                if let Some(path) = &self.shared.path {
                    app_base::open_link::open_url(cx, path.current_web_url());
                }
            }
            SharedCommand::MessageItem(index, generation, action) => {
                if !self.current_message_cache(cx) {
                    return;
                }
                let Some(item) = self.shared.visible_message_item(index, generation).cloned()
                else {
                    return;
                };
                self.run_shared_item(item, action, &conversation_id, window, cx);
            }
            SharedCommand::RecapItem(index, generation, action) => {
                if !self.recap_active()
                    || !self.initial_message_cache_current(cx)
                    || generation != self.shared.initial_generation
                {
                    return;
                }
                let Some(item) = self
                    .shared
                    .initial_item(index, generation)
                    .filter(|item| matches!(item.content, SharedContent::File(_)))
                    .cloned()
                else {
                    return;
                };
                self.run_shared_item(item, action, &conversation_id, window, cx);
            }
            // The recap UI wrapper maps these local display indices to a
            // generation-checked RecapItem. No naked index can act here.
            SharedCommand::OpenItem(_) | SharedCommand::JumpToPost(_) => {}
        }
    }

    fn run_shared_item(
        &mut self,
        item: SharedItem,
        action: MessageItemAction,
        conversation_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            MessageItemAction::CopyLink => {
                if let Some(url) = item.copy_url()
                    && !app_ui_kit::copy_guard::refused(cx)
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.to_owned()));
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(tr("conversation.notice.link_copied"), None, cx)
                    });
                }
            }
            MessageItemAction::AddTab => match item.content {
                SharedContent::File(card) => self.app.update(cx, |state, cx| {
                    state.add_file_tab(conversation_id, &item.message_id, &card, cx)
                }),
                SharedContent::Link(url) => open_add_tab_dialog(
                    self.app.clone(),
                    conversation_id.to_owned(),
                    &url,
                    window,
                    cx,
                ),
            },
            MessageItemAction::Open => match item.content {
                SharedContent::File(card) => {
                    if !open_preferred_in_app(&card.open_url, &card.name, cx)
                        && !self.preview_file(
                            card.clone(),
                            DownloadSource::Share,
                            &item.message_id,
                            window,
                            cx,
                        )
                    {
                        self.activate_file(
                            conversation_id,
                            &item.message_id,
                            card,
                            DownloadSource::Share,
                            cx,
                        );
                    }
                }
                SharedContent::Link(url) => app_ui_kit::render::hooks::open_link(&url, cx),
            },
            MessageItemAction::Download => {
                if let SharedContent::File(card) = item.content {
                    self.activate_file(
                        conversation_id,
                        &item.message_id,
                        card,
                        DownloadSource::Share,
                        cx,
                    );
                }
            }
            MessageItemAction::JumpToPost if self.recap_only => {
                let chat = Selection::Chat(conversation_id.to_owned());
                let message_id = item.message_id.clone();
                self.app
                    .update(cx, |state, cx| state.jump_to_message(chat, message_id, cx));
                chat_pop_out::activate_main_window(cx);
            }
            MessageItemAction::JumpToPost => {
                self.select_pane(ChannelPane::Posts, cx);
                self.jump_to_message(conversation_id, &item.message_id, cx);
            }
        }
    }

    pub(super) fn access_overview_active(&self, cx: &App) -> bool {
        self.shared
            .access_overview
            .as_ref()
            .is_some_and(|panel| self.access_panel_current(panel, cx))
    }

    fn access_panel_current(&self, panel: &AccessPanel, cx: &App) -> bool {
        !panel.cancelled.load(Ordering::Acquire)
            && (panel.context.demo
                || panel
                    .session_guard
                    .as_ref()
                    .is_some_and(|guard| guard.is_current()))
            && self.folder_archive_context_matches(&panel.context, cx)
    }

    fn open_access_overview(
        &mut self,
        index: usize,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A visible dialog needs its own explicit answer, including New Link.
        if self.shared.upload_conflict_open || window.has_active_dialog(cx) {
            return;
        }
        let Some(entry) = self.library_entry(index, generation) else {
            return;
        };
        let Some(folder) = self.shared.path.as_ref().map(|p| p.current().clone()) else {
            return;
        };
        let Some(conversation) = self.conversation_id() else {
            return;
        };
        if entry.is_folder()
            || entry.drive_id != folder.drive_id
            || entry.id == folder.item_id
            || entry.parent_item_id.as_deref() != Some(folder.item_id.as_str())
        {
            return;
        }
        let (demo, engine, epoch, shown) = {
            let state = self.app.read(cx);
            (
                state.mode.demo,
                state.engine.clone(),
                state.org_visibility_epoch(),
                state.shown,
            )
        };
        if !shown || self.covered {
            return;
        }
        if !demo
            && !engine
                .as_ref()
                .is_some_and(|engine| engine.can_attempt_access_overview())
        {
            self.show_notice(&tr("shared_tab.access_unavailable"), cx);
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        if !self.app.update(cx, |state, _| {
            state.register_org_leave_cancellation(epoch, &cancelled)
        }) {
            return;
        }
        let guard = if demo {
            None
        } else {
            engine
                .as_ref()
                .and_then(|engine| engine.access_overview_guard())
        };
        if !demo && guard.is_none() {
            return;
        }
        let context = FolderArchiveContext {
            conversation,
            folder,
            entry,
            index,
            generation,
            org_epoch: epoch,
            demo,
            engine: if demo {
                None
            } else {
                engine.as_ref().map(Arc::downgrade)
            },
        };
        let (parent, listed) = (context.folder.clone(), context.entry.clone());
        // This replaces the visible library pane. Cancel only unconfirmed
        // ZIP preparation/picker, not the AppState-owned confirmed download.
        self.shared.pending_folder_archive = None;
        let search = localized_input(|| tr("shared_tab.access_search"), window, cx);
        let subscription = cx.subscribe_in(&search, window, |this, input, event, _, cx| {
            if matches!(event, InputEvent::Change)
                && this
                    .shared
                    .access_overview
                    .as_ref()
                    .is_some_and(|panel| panel.search.entity_id() == input.entity_id())
            {
                cx.notify();
            }
        });
        self.shared.access_overview = Some(AccessPanel {
            context,
            revision: 0,
            confirmation: None,
            demo_mutable: demo.then_some(0),
            notice: None,
            tab: AccessTab::People,
            search,
            _search_subscription: subscription,
            cancelled: cancelled.clone(),
            session_guard: guard.clone(),
            state: if demo {
                AccessPanelState::Ready(demo_access_overview())
            } else {
                AccessPanelState::Loading
            },
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
        if demo {
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        let flag = cancelled.clone();
        let Some(guard) = guard else {
            return;
        };
        let receiver = runtime::spawn(async move {
            if !guard.is_current() {
                return Err(AccessOverviewError::Stopped);
            }
            engine
                .library_access_overview(&parent, &listed, guard.expected_key(), &flag)
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or(Err(AccessOverviewError::Unavailable));
            this.update(cx, |this, cx| {
                let same = this
                    .shared
                    .access_overview
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(&p.cancelled, &cancelled));
                if !same {
                    return;
                }
                let current = this
                    .shared
                    .access_overview
                    .as_ref()
                    .is_some_and(|p| this.access_panel_current(p, cx));
                if !current {
                    this.shared.access_overview = None;
                    cx.notify();
                    return;
                }
                if let Some(panel) = this.shared.access_overview.as_mut() {
                    panel.state = match result {
                        Ok(overview) => AccessPanelState::Ready(overview),
                        Err(error) => {
                            AccessPanelState::Failed(tr(access_overview_error_key(error)))
                        }
                    };
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn access_change_in_flight(&self, cx: &App) -> bool {
        self.shared.access_overview.as_ref().is_some_and(|panel| {
            self.access_panel_current(panel, cx)
                && matches!(panel.state, AccessPanelState::Changing)
        })
    }

    pub(super) fn escape_access_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.access_overview_active(cx) || window.has_active_dialog(cx) {
            return false;
        }
        if self.access_change_in_flight(cx) {
            return true;
        }
        if let Some(panel) = self.shared.access_overview.as_ref() {
            let search = panel.search.clone();
            if search.read(cx).focus_handle(cx).is_focused(window)
                && search.update(cx, |input, cx| {
                    input.marked_text_range(window, cx).is_some()
                })
            {
                // Let the input cancel its marked composition; the bubble
                // handler guards that Escape from the underlying folder edit.
                return false;
            }
        }
        self.run_shared(SharedCommand::CloseAccessOverview, window, cx);
        true
    }

    fn access_mutation_ready(&self, cx: &App) -> bool {
        !self.app.read(cx).mode.read_only
            && self.shared.mutation_running.is_none()
            && self.shared.uploads_running == 0
            && self.shared.creations_running == 0
            && !self.shared.upload_conflict_open
            && self.access_overview_active(cx)
            && self
                .shared
                .access_overview
                .as_ref()
                .is_some_and(|panel| matches!(panel.state, AccessPanelState::Ready(_)))
    }

    fn access_change_target(
        &self,
        flag: &Arc<AtomicBool>,
        index: usize,
        revision: u64,
        change: PermissionChange,
        cx: &App,
    ) -> Option<(Option<PermissionMutationProof>, String, bool)> {
        if !self.access_mutation_ready(cx) {
            return None;
        }
        let panel = self.shared.access_overview.as_ref()?;
        if !Arc::ptr_eq(flag, &panel.cancelled) || panel.revision != revision {
            return None;
        }
        let AccessPanelState::Ready(overview) = &panel.state else {
            return None;
        };
        let permission = overview.permissions.get(index)?;
        let demo_mutable = panel.context.demo && panel.demo_mutable == Some(index);
        let role = access_unique_change_role(overview, index, demo_mutable)?;
        if (role == AccessRole::Read && change == PermissionChange::Read)
            || (role == AccessRole::Write && change == PermissionChange::Write)
        {
            return None;
        }
        let proof = if panel.context.demo {
            if !demo_mutable || permission.mutation.is_some() {
                return None;
            }
            None
        } else {
            Some(permission.mutation.clone()?)
        };
        let is_self = proof.as_ref().is_some_and(|proof| proof.is_self());
        let name = permission
            .principals
            .first()?
            .display_name
            .clone()
            .unwrap_or_else(|| tr("common.unknown"));
        Some((proof, name, is_self))
    }

    // A callback may close only its own focused modal. Consume its ticket once
    // before closing, and return separately whether its panel/action is current.
    fn consume_access_confirmation(
        &mut self,
        flag: &Arc<AtomicBool>,
        ticket: &AccessConfirmation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, bool) {
        if !ticket.owns_dialog(window, cx) {
            return (false, false);
        }
        let same = self.shared.access_overview.as_ref().is_some_and(|panel| {
            Arc::ptr_eq(flag, &panel.cancelled)
                && panel.revision == ticket.revision
                && panel
                    .confirmation
                    .as_ref()
                    .is_some_and(|active| active.same(ticket))
        });
        let allowed = same
            && self
                .access_change_target(flag, ticket.index, ticket.revision, ticket.change, cx)
                .is_some();
        ticket.invalidate();
        if same {
            self.shared.access_overview.as_mut().unwrap().confirmation = None;
        }
        (true, allowed)
    }

    fn request_access_change(
        &mut self,
        flag: &Arc<AtomicBool>,
        index: usize,
        revision: u64,
        change: PermissionChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some((_, name, is_self)) = self.access_change_target(flag, index, revision, change, cx)
        else {
            return;
        };
        let panel = self.shared.access_overview.as_mut().unwrap();
        if let Some(old) = panel.confirmation.take() {
            old.invalidate();
        }
        if !access_requires_confirmation(change, is_self) {
            self.start_access_change(flag, index, revision, change, false, cx);
            return;
        }
        let ticket = AccessConfirmation {
            index,
            revision,
            change,
            focus: Rc::new(std::cell::RefCell::new(None)),
        };
        panel.confirmation = Some(ticket.clone());
        let view = cx.weak_entity();
        let flag = flag.clone();
        let body = tr_with(
            if is_self {
                "shared_tab.access_confirm_self"
            } else {
                "shared_tab.access_confirm_remove"
            },
            &[("name", &name)],
        );
        let title = tr(if change == PermissionChange::Remove {
            "shared_tab.access_remove_direct"
        } else {
            "shared_tab.access_overview"
        });
        let modal_ticket = ticket.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (cancel_view, confirm_view, escape_view) =
                (view.clone(), view.clone(), view.clone());
            let (cancel_flag, confirm_flag, escape_flag) =
                (flag.clone(), flag.clone(), flag.clone());
            let (cancel_ticket, confirm_ticket, escape_ticket) = (
                modal_ticket.clone(),
                modal_ticket.clone(),
                modal_ticket.clone(),
            );
            let cancel = Button::new("access-change-cancel")
                .label(tr("common.cancel"))
                .on_click(move |_, window, cx| {
                    let close = cancel_view
                        .update(cx, |view, cx| {
                            view.consume_access_confirmation(
                                &cancel_flag,
                                &cancel_ticket,
                                window,
                                cx,
                            )
                            .0
                        })
                        .unwrap_or_else(|_| {
                            let owns = cancel_ticket.owns_dialog(window, cx);
                            if owns {
                                cancel_ticket.invalidate();
                            }
                            owns
                        });
                    if close {
                        window.close_dialog(cx);
                    }
                });
            let confirm = Button::new("access-change-confirm")
                .label(tr(if change == PermissionChange::Remove {
                    "common.remove"
                } else {
                    "common.save"
                }))
                .when(change == PermissionChange::Remove, |button| button.danger())
                .on_click(move |_, window, cx| {
                    let (close, allowed) = confirm_view
                        .update(cx, |view, cx| {
                            view.consume_access_confirmation(
                                &confirm_flag,
                                &confirm_ticket,
                                window,
                                cx,
                            )
                        })
                        .unwrap_or((false, false));
                    if !close {
                        return;
                    }
                    window.close_dialog(cx);
                    if allowed {
                        confirm_view
                            .update(cx, |view, cx| {
                                view.start_access_change(
                                    &confirm_flag,
                                    index,
                                    revision,
                                    change,
                                    true,
                                    cx,
                                )
                            })
                            .ok();
                    }
                });
            alert
                .title(title.clone())
                .description(body.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            div()
                                .debug_selector(|| "access-change-cancel".into())
                                .child(cancel),
                        )
                        .child(
                            div()
                                .debug_selector(|| "access-change-confirm".into())
                                .child(confirm),
                        ),
                )
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    escape_view
                        .update(cx, |view, cx| {
                            view.consume_access_confirmation(
                                &escape_flag,
                                &escape_ticket,
                                window,
                                cx,
                            )
                            .0
                        })
                        .unwrap_or_else(|_| {
                            let owns = escape_ticket.owns_dialog(window, cx);
                            if owns {
                                escape_ticket.invalidate();
                            }
                            owns
                        })
                })
        });
        // WindowState gives this modal a fresh root FocusHandle synchronously.
        // Never substitute a later handle: that may belong to another dialog.
        *ticket.focus.borrow_mut() = window.focused(cx);
    }

    fn start_access_change(
        &mut self,
        flag: &Arc<AtomicBool>,
        index: usize,
        revision: u64,
        change: PermissionChange,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((proof, _, is_self)) =
            self.access_change_target(flag, index, revision, change, cx)
        else {
            return;
        };
        if access_requires_confirmation(change, is_self) && !confirmed {
            return;
        }
        let Some(panel) = self.shared.access_overview.as_mut() else {
            return;
        };
        let Some(next_revision) = panel.revision.checked_add(1) else {
            return;
        };
        panel.revision = next_revision;
        panel.notice = None;
        if panel.context.demo {
            let AccessPanelState::Ready(overview) = &mut panel.state else {
                return;
            };
            match change {
                PermissionChange::Read => {
                    overview.permissions[index].roles = vec![AccessRole::Read]
                }
                PermissionChange::Write => {
                    overview.permissions[index].roles = vec![AccessRole::Write]
                }
                PermissionChange::Remove => {
                    overview.permissions.remove(index);
                    panel.demo_mutable = None;
                }
            }
            panel.notice = Some(tr(access_applied_key(change)));
            cx.notify();
            return;
        }
        let (Some(proof), Some(engine), Some(guard)) = (
            proof,
            panel.context.engine.as_ref().and_then(Weak::upgrade),
            panel.session_guard.clone(),
        ) else {
            return;
        };
        let parent = panel.context.folder.clone();
        let listed = panel.context.entry.clone();
        let flag = flag.clone();
        let worker_flag = flag.clone();
        let settlement = {
            let state = self.app.read(cx);
            AccessSettlement {
                account: state.account.clone(),
                store: Arc::downgrade(&state.store),
                engine: Arc::downgrade(&engine),
                org_epoch: panel.context.org_epoch,
                guard: guard.clone(),
            }
        };
        let app = self.app.downgrade();
        panel.state = AccessPanelState::Changing;
        cx.notify();
        let receiver = runtime::spawn(async move {
            let result = engine
                .mutate_library_permission(
                    &parent,
                    &listed,
                    guard.expected_key(),
                    proof,
                    change,
                    is_self && confirmed,
                    &worker_flag,
                )
                .await;
            // Do not retry mutations. Only a fresh read may follow, and refusal
            // or ambiguity disables every returned mutation capability.
            let refreshed = if guard.is_current() && !worker_flag.load(Ordering::Acquire) {
                engine
                    .library_access_overview(&parent, &listed, guard.expected_key(), &worker_flag)
                    .await
            } else {
                Err(AccessOverviewError::Stopped)
            };
            (result, refreshed)
        });
        cx.spawn(async move |this, cx| {
            let (result, refreshed) = receiver.await.unwrap_or((
                PermissionMutationResult::Unconfirmed,
                Err(AccessOverviewError::Unavailable),
            ));
            let handled = this
                .update(cx, |this, cx| {
                    let current = this.shared.access_overview.as_ref().is_some_and(|panel| {
                        Arc::ptr_eq(&panel.cancelled, &flag)
                            && panel.revision == next_revision
                            && this.access_panel_current(panel, cx)
                    });
                    if !current || !settlement.is_current(this.app.read(cx)) {
                        return false;
                    }
                    let panel = this.shared.access_overview.as_mut().unwrap();
                    let applied = matches!(result, PermissionMutationResult::Applied);
                    panel.notice = Some(tr(access_mutation_key(result, change)));
                    panel.state = match refreshed {
                        Ok(mut overview) => {
                            if !applied {
                                for permission in &mut overview.permissions {
                                    permission.mutation = None;
                                }
                            }
                            AccessPanelState::Ready(overview)
                        }
                        Err(error) => {
                            AccessPanelState::Failed(tr(access_overview_error_key(error)))
                        }
                    };
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            // Navigation can cancel the panel or destroy its view entirely;
            // it cannot turn an already dispatched write into a known refusal.
            // Report the settled outcome only to its still-current owner.
            if !handled {
                app.update(cx, |state, cx| {
                    settlement.publish_if_unhandled(handled, result, change, state, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn folder_archive_context_matches(&self, context: &FolderArchiveContext, cx: &App) -> bool {
        let state = self.app.read(cx);
        !self.covered
            && state.shown
            && state.org_visibility_epoch() == context.org_epoch
            && state.mode.demo == context.demo
            && self.conversation_id().as_deref() == Some(context.conversation.as_str())
            && self
                .shared
                .path
                .as_ref()
                .is_some_and(|path| path.current() == &context.folder)
            && self
                .library_entry(context.index, context.generation)
                .as_ref()
                == Some(&context.entry)
            && (context.demo
                || context
                    .engine
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .zip(state.engine.as_ref())
                    .is_some_and(|(old, current)| Arc::ptr_eq(&old, current)))
    }

    fn selected_archive_available(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        if self.covered
            || self.access_overview_active(cx)
            || self.shared.upload_conflict_open
            || !self.shared.pending_upload_conflicts.is_empty()
            || self.shared.mutation_running.is_some()
            || self.shared.uploads_running > 0
            || self.shared.creations_running > 0
            || !state.shown
            || !self.shared_active()
            || self.shared.scope != SharedScope::Library
            || state.mode.context != state::account_context::TeamsContext::Work
        {
            return false;
        }
        let Some(channel) = self.channel_id() else {
            return false;
        };
        if !matches!(&state.selection, Some(Selection::Channel(selected)) if selected == &channel)
            || state.store.channel(&channel).ok().flatten().is_none()
        {
            return false;
        }
        if state.mode.demo {
            state.engine.is_none()
        } else {
            state.engine.as_ref().is_some_and(|engine| {
                Arc::ptr_eq(engine.store(), &state.store) && engine.can_attempt_folder_download()
            })
        }
    }

    fn selected_archive_context_matches(&self, context: &SelectedArchiveContext, cx: &App) -> bool {
        let state = self.app.read(cx);
        self.selected_archive_available(cx)
            && state.org_visibility_epoch() == context.org_epoch
            && state.mode.demo == context.demo
            && self.channel_id().as_deref() == Some(context.conversation.as_str())
            && context
                .store
                .upgrade()
                .is_some_and(|store| Arc::ptr_eq(&store, &state.store))
            && state
                .store
                .channel(&context.conversation)
                .ok()
                .flatten()
                .is_some_and(|channel| channel.team_id == context.team_id)
            && self
                .shared
                .path
                .as_ref()
                .is_some_and(|path| path.current() == &context.folder)
            && self
                .shared
                .selected_archive_entries(context.generation, context.demo)
                .as_ref()
                == Some(&context.entries)
            && match (&context.engine, &context.session, &state.engine) {
                (Some(previous), Some(session), Some(engine)) if !context.demo => {
                    previous
                        .upgrade()
                        .is_some_and(|old| Arc::ptr_eq(&old, engine))
                        && session.is_current()
                        && engine.remote().session().cache_key() == session.expected_key()
                }
                (None, None, None) => context.demo,
                _ => false,
            }
    }

    pub(super) fn selected_archive_active(&self, cx: &App) -> bool {
        self.shared
            .pending_folder_archive
            .as_ref()
            .filter(|pending| !pending.flag.load(Ordering::Acquire))
            .and_then(|pending| pending.selected.as_ref())
            .is_some_and(|context| self.selected_archive_context_matches(context, cx))
    }

    pub(super) fn escape_selected_archive(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.selected_archive_active(cx) || window.has_active_dialog(cx) {
            return false;
        }
        self.shared.cancel_selected_archive();
        window.focus(&self.focus_handle, cx);
        cx.notify();
        true
    }

    fn archive_context_matches(&self, context: &ArchiveRequestContext, cx: &App) -> bool {
        match context {
            ArchiveRequestContext::Folder(context) => {
                self.folder_archive_context_matches(context, cx)
            }
            ArchiveRequestContext::Selected(context) => {
                self.selected_archive_context_matches(context, cx)
            }
        }
    }

    fn download_selected_archive(&mut self, generation: u64, cx: &mut Context<Self>) {
        if !self.current_library_generation(generation) || !self.selected_archive_available(cx) {
            return;
        }
        if self.shared.pending_folder_archive.is_some() {
            self.show_notice(&tr("shared_tab.folder_archive_busy"), cx);
            return;
        }
        let demo = self.app.read(cx).mode.demo;
        let Some(entries) = self.shared.selected_archive_entries(generation, demo) else {
            self.show_notice(&tr("shared_tab.selected_archive_unavailable"), cx);
            return;
        };
        let Some(folder) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        let Some(conversation) = self.channel_id() else {
            return;
        };
        let context = {
            let state = self.app.read(cx);
            let Some(channel) = state.store.channel(&conversation).ok().flatten() else {
                return;
            };
            let session = state.engine.as_ref().and_then(|engine| {
                let session = engine.remote().session();
                session.epoch_guard(session.cache_key())
            });
            SelectedArchiveContext {
                conversation,
                team_id: channel.team_id,
                folder,
                entries,
                generation,
                org_epoch: state.org_visibility_epoch(),
                demo: state.mode.demo,
                engine: state.engine.as_ref().map(Arc::downgrade),
                store: Arc::downgrade(&state.store),
                session,
            }
        };
        if !self.selected_archive_context_matches(&context, cx) {
            return;
        }
        let listed = context
            .entries
            .iter()
            .map(|(_, entry)| entry.clone())
            .collect::<Vec<_>>();
        let native = if context.demo {
            None
        } else {
            let state = self.app.read(cx);
            let Some(engine) = state.engine.as_ref() else {
                return;
            };
            match engine.library_selected_archive_context(
                &context.conversation,
                &context.folder,
                &listed,
            ) {
                Ok(Some(native)) if native.is_current() => Some(native),
                _ => {
                    self.show_notice(&tr("shared_tab.selected_archive_unavailable"), cx);
                    return;
                }
            }
        };
        if !self.selected_archive_context_matches(&context, cx) {
            return;
        }
        let Some(permit) = try_folder_archive_permit() else {
            self.show_notice(&tr("shared_tab.folder_archive_busy"), cx);
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        if !self.app.update(cx, |state, _| {
            state.register_org_leave_cancellation(context.org_epoch, &cancelled)
        }) {
            return;
        }
        self.shared.pending_folder_archive = Some(PendingFolderArchive {
            flag: cancelled.clone(),
            permit: Some(permit),
            preparation: None,
            selected: Some(context.clone()),
        });
        cx.notify();
        let watch_flag = cancelled.clone();
        let watch_context = context.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if !this.shared.owns_folder_archive(&watch_flag) {
                            return false;
                        }
                        if watch_flag.load(Ordering::Acquire)
                            || !this.selected_archive_context_matches(&watch_context, cx)
                        {
                            this.shared.cancel_folder_archive_preparation(&watch_flag);
                            cx.notify();
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
        if context.demo {
            let result = PreparedFolderArchive::prepare_demo_selection(
                &self.demo_library,
                &context.folder,
                &listed,
            );
            self.selected_archive_prepared(context, result, cancelled, cx);
            return;
        }
        let Some(native) = native else {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            cx.notify();
            return;
        };
        let flag = cancelled.clone();
        let (receiver, preparation) = runtime::spawn_abortable(async move {
            PreparedFolderArchive::prepare_work_selection(native, &flag).await
        });
        if let Some(pending) = &mut self.shared.pending_folder_archive {
            pending.preparation = Some(preparation);
        } else {
            preparation.abort();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err(FolderArchiveError::Stopped));
            this.update(cx, |this, cx| {
                this.selected_archive_prepared(context, result, cancelled, cx)
            })
            .ok();
        })
        .detach();
    }

    fn selected_archive_prepared(
        &mut self,
        context: SelectedArchiveContext,
        result: Result<PreparedFolderArchive, FolderArchiveError>,
        cancelled: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        if !self.shared.owns_folder_archive(&cancelled) {
            return;
        }
        match result {
            Ok(prepared) => {
                if let Some(pending) = &mut self.shared.pending_folder_archive {
                    pending.preparation = None;
                }
                let context = ArchiveRequestContext::Selected(context);
                self.choose_archive_destination(context, prepared, cancelled, cx);
            }
            Err(error) => {
                self.shared.cancel_folder_archive_preparation(&cancelled);
                self.show_notice(&folder_archive_error_message(&error), cx);
                cx.notify();
            }
        }
    }

    fn download_folder_archive(&mut self, index: usize, generation: u64, cx: &mut Context<Self>) {
        let Some(entry) = self.library_entry(index, generation) else {
            return;
        };
        let Some(folder) = self.shared.path.as_ref().map(|p| p.current().clone()) else {
            return;
        };
        let Some(conversation) = self.conversation_id() else {
            return;
        };
        if !entry.is_folder() || !entry.can_modify_in(&folder) {
            return;
        }
        let (demo, engine, epoch, shown) = {
            let state = self.app.read(cx);
            (
                state.mode.demo,
                state.engine.clone(),
                state.org_visibility_epoch(),
                state.shown,
            )
        };
        if !shown || self.covered {
            return;
        }
        if !demo
            && !engine
                .as_ref()
                .is_some_and(|engine| engine.can_attempt_folder_download())
        {
            self.show_notice(&tr("shared_tab.folder_archive_unsupported"), cx);
            return;
        }
        let Some(permit) = try_folder_archive_permit() else {
            self.show_notice(&tr("shared_tab.folder_archive_busy"), cx);
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        if !self.app.update(cx, |state, _| {
            state.register_org_leave_cancellation(epoch, &cancelled)
        }) {
            return;
        }
        let context = FolderArchiveContext {
            conversation,
            folder,
            entry,
            index,
            generation,
            org_epoch: epoch,
            demo,
            engine: if demo {
                None
            } else {
                engine.as_ref().map(Arc::downgrade)
            },
        };
        self.shared.pending_folder_archive = Some(PendingFolderArchive {
            flag: cancelled.clone(),
            permit: Some(permit),
            preparation: None,
            selected: None,
        });

        // In addition to synchronous generation invalidation, observe external
        // state changes (org/engine visibility, chat details closure) while
        // the picker or read-only scan is outstanding. A stale watcher never
        // cancels a successor because the ownership flag must match.
        let (watch_context, watch_flag) = (context.clone(), cancelled.clone());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if !this.shared.owns_folder_archive(&watch_flag) {
                            return false;
                        }
                        if watch_flag.load(Ordering::Acquire)
                            || !this.folder_archive_context_matches(&watch_context, cx)
                        {
                            this.shared.cancel_folder_archive_preparation(&watch_flag);
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();

        if demo {
            let result = PreparedFolderArchive::prepare_demo(
                &self.demo_library,
                &context.folder,
                &context.entry,
            );
            self.folder_archive_prepared(context, result, cancelled, cx);
            return;
        }
        let Some(engine) = engine else {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            return;
        };
        let (parent, listed, flag) = (
            context.folder.clone(),
            context.entry.clone(),
            cancelled.clone(),
        );
        let (receiver, preparation) = runtime::spawn_abortable(async move {
            PreparedFolderArchive::prepare_work(&engine, &parent, &listed, &flag).await
        });
        if let Some(pending) = &mut self.shared.pending_folder_archive {
            pending.preparation = Some(preparation);
        } else {
            preparation.abort();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err(FolderArchiveError::Stopped));
            this.update(cx, |this, cx| {
                this.folder_archive_prepared(context, result, cancelled, cx)
            })
            .ok();
        })
        .detach();
    }

    fn folder_archive_prepared(
        &mut self,
        context: FolderArchiveContext,
        result: Result<PreparedFolderArchive, FolderArchiveError>,
        cancelled: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        if !self.shared.owns_folder_archive(&cancelled) {
            return;
        }
        if cancelled.load(Ordering::Acquire) || !self.folder_archive_context_matches(&context, cx) {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            return;
        }
        if let Some(pending) = &mut self.shared.pending_folder_archive {
            pending.preparation = None;
        }
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(error) => {
                self.shared.cancel_folder_archive_preparation(&cancelled);
                self.show_notice(&folder_archive_error_message(&error), cx);
                return;
            }
        };
        self.choose_archive_destination(
            ArchiveRequestContext::Folder(context),
            prepared,
            cancelled,
            cx,
        );
    }

    fn choose_archive_destination(
        &mut self,
        context: ArchiveRequestContext,
        prepared: PreparedFolderArchive,
        cancelled: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        if !self.shared.owns_folder_archive(&cancelled)
            || cancelled.load(Ordering::Acquire)
            || !self.archive_context_matches(&context, cx)
        {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            cx.notify();
            return;
        }
        let state = self.app.read(cx);
        if !prepared.matches(context.demo(), state.engine.as_ref()) {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            cx.notify();
            return;
        }
        let ask = downloads::load_ask_where(&self.app.read(cx).store);
        if !ask {
            let directory = if context.demo() {
                downloads::demo_directory()
            } else {
                downloads::downloads_directory()
            };
            if std::fs::create_dir_all(&directory).is_err() {
                self.shared.cancel_folder_archive_preparation(&cancelled);
                self.show_notice(&tr("shared_tab.folder_archive_failed"), cx);
                return;
            }
            self.queue_folder_archive(context, prepared, directory, cancelled, cx);
            return;
        }
        let prompt = tr_with(
            "shared_tab.folder_archive_destination",
            &[
                ("count", &prepared.file_count().to_string()),
                (
                    "size",
                    &app_base::format::file_size_label(prepared.total_bytes()),
                ),
            ],
        );
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            let directory = match receiver.await {
                Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.pop(),
                _ => None,
            };
            this.update(cx, |this, cx| {
                if let Some(directory) = directory {
                    this.queue_folder_archive(context, prepared, directory, cancelled, cx);
                } else {
                    this.shared.cancel_folder_archive_preparation(&cancelled);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn queue_folder_archive(
        &mut self,
        context: ArchiveRequestContext,
        prepared: PreparedFolderArchive,
        directory: PathBuf,
        cancelled: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        // An abandoned picker or scan cannot take a later preparation's
        // permit or start an archive after the original context disappeared.
        if !self.shared.owns_folder_archive(&cancelled) {
            return;
        }
        if cancelled.load(Ordering::Acquire) || !self.archive_context_matches(&context, cx) {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            cx.notify();
            return;
        }
        let state = self.app.read(cx);
        if !prepared.matches(context.demo(), state.engine.as_ref()) {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            cx.notify();
            return;
        }
        let Some(destination) = downloads::BulkDestination::confirm(&directory) else {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            self.show_notice(&tr("shared_tab.folder_archive_failed"), cx);
            return;
        };
        let Some(permit) = self.shared.take_folder_archive_permit(&cancelled) else {
            self.shared.cancel_folder_archive_preparation(&cancelled);
            return;
        };
        let target = directory.join(prepared.suggested_name());
        let started = self.app.update(cx, |state, cx| {
            state.start_folder_archive(
                context.conversation(),
                context.org_epoch(),
                prepared,
                target,
                destination,
                cancelled,
                permit,
                cx,
            )
        });
        if !started {
            self.show_notice(&tr("shared_tab.folder_archive_cancelled"), cx);
        }
        cx.notify();
    }

    fn download_selected(&mut self, generation: u64, cx: &mut Context<Self>) {
        if !self.current_library_generation(generation) {
            return;
        }
        let Some(files) = self.shared.selected_files(generation) else {
            self.show_notice(&tr("shared_tab.bulk_unavailable"), cx);
            return;
        };
        let Some(conversation) = self.conversation_id() else {
            return;
        };
        let (demo, ask) = {
            let state = self.app.read(cx);
            (state.mode.demo, downloads::load_ask_where(&state.store))
        };
        if !ask {
            let directory = if demo {
                downloads::demo_directory()
            } else {
                downloads::downloads_directory()
            };
            if std::fs::create_dir_all(&directory).is_err() {
                self.show_notice(&tr("shared_tab.bulk_unavailable"), cx);
                return;
            }
            self.queue_selected_downloads(&conversation, generation, files, directory, cx);
            return;
        }
        // One destination for the batch, never a sequence of Save As dialogs.
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("shared_tab.bulk_destination").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = receiver.await else {
                return;
            };
            if paths.len() != 1 {
                return;
            }
            let directory = paths.remove(0);
            this.update(cx, |this, cx| {
                if directory.is_dir() {
                    this.queue_selected_downloads(&conversation, generation, files, directory, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn queue_selected_downloads(
        &mut self,
        conversation: &str,
        generation: u64,
        files: Vec<DriveEntry>,
        directory: PathBuf,
        cx: &mut Context<Self>,
    ) {
        // A delayed directory picker may return after navigation/selection changed.
        if self.conversation_id().as_deref() != Some(conversation)
            || !self.current_library_generation(generation)
            || self.shared.selected_files(generation).as_ref() != Some(&files)
        {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("shared_tab.item_changed"), None, cx)
            });
            return;
        }
        let Some(destination) = downloads::BulkDestination::confirm(&directory) else {
            self.show_notice(&tr("shared_tab.bulk_unavailable"), cx);
            return;
        };
        let targets =
            downloads::bulk_targets(&directory, files.iter().map(|file| file.name.as_str()));
        let count = files.len();
        let started = self.app.update(cx, |state, cx| {
            let mut started = 0;
            for (file, target) in files.into_iter().zip(targets) {
                let key = DownloadKey::new(conversation, LIBRARY_KEY, &file.web_url);
                // Resolve each selected item afresh by drive/item identity, rather
                // than relying on a previously cached preauthorized download URL.
                let source = DownloadSource::Library(library_file(&file, None, Instant::now()));
                if state.start_bulk_download(
                    key,
                    file_card(&file),
                    source,
                    target,
                    destination.clone(),
                    cx,
                ) {
                    started += 1;
                }
            }
            state.raise_notice(
                tr_with(
                    "shared_tab.bulk_queued",
                    &[
                        ("count", &started.to_string()),
                        ("total", &count.to_string()),
                    ],
                ),
                None,
                cx,
            );
            started
        });
        if started > 0 {
            self.shared.selected.clear();
        }
        cx.notify();
    }

    fn toggle_shared_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shared_active() {
            return;
        }
        if self.shared.search.is_some() {
            self.shared.close_search();
            window.focus(&self.focus_handle, cx);
        } else {
            let placeholder = match self.shared.scope {
                SharedScope::Library => "shared_tab.filter_folder",
                SharedScope::Messages => "shared_tab.search_shared",
            };
            let input = localized_input(move || tr(placeholder), window, cx);
            let subscription = cx.subscribe_in(&input, window, Self::on_shared_search_event);
            self.shared.search = Some((input.clone(), subscription));
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn shared_search_has_focus(&self, window: &Window, cx: &App) -> bool {
        if let Some(panel) = self
            .shared
            .access_overview
            .as_ref()
            .filter(|panel| self.access_panel_current(panel, cx))
        {
            return panel.search.read(cx).focus_handle(cx).is_focused(window);
        }
        self.shared_active()
            && self
                .shared
                .search
                .as_ref()
                .is_some_and(|(input, _)| input.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(super) fn close_shared_search_on_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.access_overview_active(cx) {
            return self.escape_access_panel(window, cx);
        }
        if !self.shared_active() {
            return false;
        }
        let Some((input, _)) = self.shared.search.as_ref() else {
            return false;
        };
        let input = input.clone();
        if !input.read(cx).focus_handle(cx).is_focused(window)
            || input.update(cx, |input, cx| {
                input.marked_text_range(window, cx).is_some()
            })
        {
            return false;
        }
        self.toggle_shared_search(window, cx);
        true
    }

    fn can_load_older_shared_history(&self, cx: &App) -> bool {
        if !self.current_message_cache(cx) || !self.shared.message_cache.wants_server_history() {
            return false;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return false;
        };
        let state = self.app.read(cx);
        if state.engine.is_none() && state.personal_session.is_none() {
            return false;
        }
        state
            .store
            .sync_state(&conversation_id)
            .ok()
            .flatten()
            .is_none_or(|sync| sync.has_more)
    }

    fn load_older_shared_history(&mut self, generation: u64, cx: &mut Context<Self>) {
        if !self.can_load_older_shared_history(cx) || generation != self.shared.message_generation {
            return;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let state = self.app.read(cx);
        let (epoch, store, engine, personal_session) = (
            state.org_visibility_epoch(),
            state.store.clone(),
            state.engine.clone(),
            state.personal_session.clone(),
        );
        if engine.is_none() && personal_session.is_none() {
            return;
        }

        let request = Arc::new(());
        self.shared.message_cache.server_history_loading = Some(request.clone());
        self.shared.message_cache.server_history_failed = false;
        cx.notify();

        let task_id = conversation_id.clone();
        let store_for_task = store.clone();
        let receiver = if let Some(engine) = engine {
            runtime::spawn(async move { engine.load_older(&task_id).await })
        } else {
            let session = personal_session.unwrap();
            runtime::spawn(async move {
                state::personal_sync::load_older_personal(session, store_for_task, task_id).await
            })
        };

        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                // Not the generation: the loaded messages, a new one and typing all change it.
                let context = (conversation_id.clone(), epoch);
                let cache = &this.shared.message_cache;
                let asked = cache.server_history_loading.as_ref();
                if !asked.is_some_and(|asked| Arc::ptr_eq(asked, &request))
                    || cache.context.as_ref() != Some(&context)
                    || !cache.matches_store(&store)
                {
                    return;
                }
                let more = store.sync_state(&conversation_id).ok().flatten();
                let more = more.is_none_or(|sync| sync.has_more);
                let loaded = result.ok().and_then(Result::ok);
                let loaded = loaded.map(|records| (records.len(), more));
                let failed = loaded.is_none();
                this.shared.message_cache.take_server_history(loaded);
                if !failed {
                    this.refresh_shared_items(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn on_shared_search_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared_active()
            && self
                .shared
                .search
                .as_ref()
                .is_some_and(|(active, _)| active.entity_id() == input.entity_id())
        {
            match event {
                InputEvent::Change => {
                    self.shared.set_query(input.read(cx).value().to_string());
                    cx.notify();
                }
                InputEvent::PressEnter { .. }
                    if self.shared.scope == SharedScope::Messages
                        && self.can_load_older_shared_history(cx) =>
                {
                    self.load_older_shared_history(self.shared.message_generation, cx);
                }
                _ => {}
            }
        }
    }

    fn load_library(&mut self, cx: &mut Context<Self>) {
        self.shared.cancel_bulk_delete();
        let Some(channel_id) = self.channel_id() else {
            return;
        };
        self.shared.invalidate_library_generation();
        self.shared.clear_edit();
        self.shared.selected.clear();
        let generation = self.shared.generation;
        self.shared.listing = Listing::Loading;
        cx.notify();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let folder = self.shared.path.as_ref().map(|path| path.current().clone());
        let at_root = self
            .shared
            .path
            .as_ref()
            .is_none_or(|path| path.crumbs().len() == 1);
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
            let entries = if at_root {
                engine
                    .channel_library_children(&channel_id, &target)
                    .await?
            } else {
                engine.library_children(&target).await?
            };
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
                    self.shared.path = Some(LibraryPath::new(Crumb {
                        name: root.name.clone(),
                        folder: root.folder(),
                        web_url: root.web_url,
                    }));
                }
                self.shared.listing = Listing::Ready(sorted_entries(entries));
                self.shared.listed_at = Some(Instant::now());
            }
            Err(reason) => self.shared.listing = Listing::Failed(reason),
        }
        cx.notify();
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
        if self.app.read(cx).mode.read_only || self.shared.mutation_running.is_some() {
            return;
        }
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
        self.shared.clear_edit();
        let name = entry
            .as_ref()
            .map(|entry| split_extension(entry).0.to_owned())
            .unwrap_or_default();
        self.shared.rename_entry = entry;
        let input = match &self.new_folder_input {
            Some(input) => input.clone(),
            None => {
                let input = localized_input(|| tr(NEW_FOLDER_PLACEHOLDER), window, cx);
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.create_folder(cx);
            if !self.shared.new_folder_open {
                self.return_to_files(window, cx);
            }
        }
    }

    pub(super) fn escape_new_folder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_closed = self.close_new_folder(cx);
        if is_closed {
            self.return_to_files(window, cx);
        }
        is_closed
    }

    fn close_new_folder(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.shared.new_folder_open {
            return false;
        }
        self.shared.clear_edit();
        cx.notify();
        true
    }

    fn create_folder(&mut self, cx: &mut Context<Self>) {
        if !self.shared.new_folder_open
            || self.access_overview_active(cx)
            || self.app.read(cx).mode.read_only
            || self.pane != ChannelPane::Shared
            || self.shared.scope != SharedScope::Library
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
        if let Some(entry) = self.shared.rename_entry.clone() {
            if !self.library_mutation_allowed(cx) {
                return;
            }
            let name = format!("{name}{}", split_extension(&entry).1);
            if name == entry.name {
                self.shared.clear_edit();
                cx.notify();
            } else {
                self.shared.clear_edit();
                self.change_library_item(entry, LibraryChange::Rename(name), cx);
            }
            return;
        }
        self.shared.new_folder_open = false;
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            self.demo_library.create_folder(&parent.item_id, &name);
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        self.shared.creations_running += 1;
        cx.notify();
        let target = parent.clone();
        let receiver =
            runtime::spawn(async move { engine.create_library_folder(&target, &name, true).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                this.shared.creations_running = this.shared.creations_running.saturating_sub(1);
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
    }

    fn library_mutation_allowed(&self, cx: &App) -> bool {
        !self.access_overview_active(cx)
            && self.pane == ChannelPane::Shared
            && self.shared.scope == SharedScope::Library
            && self.channel_id().is_some()
            && !self.app.read(cx).mode.read_only
            && self.shared.mutation_running.is_none()
            && self.shared.uploads_running == 0
            && self.shared.creations_running == 0
            && matches!(&self.shared.listing, Listing::Ready(_))
    }

    fn bulk_delete_plan(&self, generation: u64, cx: &App) -> Option<BulkDeletePlan> {
        if self.covered || !self.library_mutation_allowed(cx) {
            return None;
        }
        let state = self.app.read(cx);
        if !state.shown || (!state.mode.demo && state.engine.is_none()) {
            return None;
        }
        Some(BulkDeletePlan {
            conversation: self.conversation_id()?,
            folder: self.shared.path.as_ref()?.current().clone(),
            generation,
            org_epoch: state.org_visibility_epoch(),
            files: self.shared.selected_mutable_files(generation)?,
            demo: state.mode.demo,
            engine: state.engine.as_ref().map(Arc::downgrade),
        })
    }

    pub(super) fn cancel_bulk_delete_if_session_changed(&mut self, cx: &App) {
        let state = self.app.read(cx);
        if self
            .shared
            .message_cache
            .context
            .as_ref()
            .is_some_and(|(_, epoch)| {
                *epoch != state.org_visibility_epoch()
                    || !self.shared.message_cache.matches_store(&state.store)
            })
        {
            self.shared.message_cache = MessageCache::default();
            self.shared.set_items(Vec::new());
            self.shared.message_list.reset();
            self.shared.message_generation += 1;
            self.shared.initial_generation += 1;
        }
        if self
            .shared
            .pending_folder_archive
            .as_ref()
            .and_then(|pending| pending.selected.as_ref())
            .is_some_and(|panel| !self.selected_archive_context_matches(panel, cx))
        {
            self.shared.cancel_selected_archive();
        }
        if self
            .shared
            .access_overview
            .as_ref()
            .is_some_and(|panel| !self.access_panel_current(panel, cx))
        {
            self.shared.access_overview = None;
        }
        let Some(batch) = self.shared.bulk_delete_cancel.as_ref() else {
            return;
        };
        let state = self.app.read(cx);
        let same_engine = state.engine.as_ref().is_some_and(|current| {
            batch
                .engine
                .upgrade()
                .is_some_and(|previous| Arc::ptr_eq(&previous, current))
        });
        if !same_engine || state.mode.read_only || state.mode.demo {
            self.shared.cancel_bulk_delete();
        }
    }

    fn bulk_delete_context_matches(&self, plan: &BulkDeletePlan, cx: &App) -> bool {
        let state = self.app.read(cx);
        !self.covered
            && state.shown
            && state.org_visibility_epoch() == plan.org_epoch
            && self.conversation_id().as_deref() == Some(plan.conversation.as_str())
            && self.shared_active()
            && self.shared.scope == SharedScope::Library
            && self
                .shared
                .path
                .as_ref()
                .is_some_and(|path| path.current() == &plan.folder)
            && !state.mode.read_only
            && state.mode.demo == plan.demo
            && match (&plan.engine, &state.engine) {
                (Some(previous), Some(current)) => previous
                    .upgrade()
                    .is_some_and(|previous| Arc::ptr_eq(&previous, current)),
                (None, None) => plan.demo,
                _ => false,
            }
    }

    fn bulk_delete_report(
        &mut self,
        confirmed: usize,
        total: usize,
        stopped: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let result = tr_with(
            "shared_tab.bulk_delete_result",
            &[
                ("count", &confirmed.to_string()),
                ("total", &total.to_string()),
            ],
        );
        let result = match stopped {
            Some(reason) => format!("{result} {reason}"),
            None => result,
        };
        self.app
            .update(cx, |state, cx| state.raise_notice(result, None, cx));
    }

    fn start_bulk_delete(&mut self, plan: BulkDeletePlan, cx: &mut Context<Self>) {
        if !self.bulk_delete_context_matches(&plan, cx)
            || !self.library_mutation_allowed(cx)
            || self.shared.selected_mutable_files(plan.generation).as_ref() != Some(&plan.files)
        {
            self.show_notice(&tr("shared_tab.item_changed"), cx);
            return;
        }
        let total = plan.files.len();
        if plan.demo {
            let mut confirmed = 0;
            let mut stopped = None;
            for entry in &plan.files {
                if !self
                    .demo_library
                    .children(&plan.folder.item_id)
                    .iter()
                    .any(|current| current == entry && !current.is_folder())
                {
                    stopped = Some(tr("shared_tab.item_changed"));
                    break;
                }
                if !self
                    .demo_library
                    .delete_item(&plan.folder.item_id, &entry.id)
                {
                    stopped = Some(tr("shared_tab.change_failed"));
                    break;
                }
                confirmed += 1;
            }
            self.bulk_delete_report(confirmed, total, stopped, cx);
            self.load_library(cx);
            return;
        }
        let Some(engine) = plan.engine.as_ref().and_then(Weak::upgrade) else {
            self.show_notice(&tr("conversation.notice.not_connected"), cx);
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        if !self.app.update(cx, |state, _| {
            state.register_org_leave_cancellation(plan.org_epoch, &cancelled)
        }) {
            self.show_notice(&tr("shared_tab.item_changed"), cx);
            return;
        }
        self.shared.invalidate_library_generation();
        let operation = self.shared.generation;
        self.shared.mutation_running = Some(operation);
        self.shared.bulk_delete_cancel = Some(BulkDeleteCancellation {
            flag: cancelled.clone(),
            engine: Arc::downgrade(&engine),
        });
        self.shared.bulk_delete_progress = Some((0, total));
        self.shared.selected.clear();
        self.shared.clear_edit();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut confirmed = 0;
            let mut stopped = None;
            for entry in &plan.files {
                let active = this
                    .update(cx, |this, cx| {
                        this.shared.mutation_running == Some(operation)
                            && this.shared.generation == operation
                            && this.bulk_delete_context_matches(&plan, cx)
                            && !cancelled.load(Ordering::Acquire)
                    })
                    .unwrap_or(false);
                if !active {
                    stopped = Some(tr("shared_tab.bulk_delete_cancelled"));
                    break;
                }
                let (engine, folder, entry, cancelled) = (
                    engine.clone(),
                    plan.folder.clone(),
                    entry.clone(),
                    cancelled.clone(),
                );
                let receiver = runtime::spawn(async move {
                    engine
                        .delete_library_file_guarded(&folder, &entry, &cancelled)
                        .await
                });
                match receiver.await {
                    Ok(Ok(true)) => {
                        confirmed += 1;
                        this.update(cx, |this, cx| {
                            if this.shared.mutation_running == Some(operation)
                                && this.shared.bulk_delete_cancel.is_some()
                                && this.bulk_delete_context_matches(&plan, cx)
                            {
                                this.shared.bulk_delete_progress = Some((confirmed, total));
                                cx.notify();
                            }
                        })
                        .ok();
                    }
                    Ok(Ok(false)) => {
                        stopped = Some(tr("shared_tab.bulk_delete_cancelled"));
                        break;
                    }
                    Ok(Err(error)) => {
                        stopped = Some(library_mutation_error(&error));
                        break;
                    }
                    Err(_) => {
                        stopped = Some(tr("shared_tab.change_unconfirmed"));
                        break;
                    }
                }
            }
            this.update(cx, |this, cx| {
                if this.shared.mutation_running != Some(operation) {
                    return;
                }
                let refresh = this.shared.finish_bulk_delete(operation, &plan.folder);
                // Don't deliver an old account's result into a different session.
                let same_session = this
                    .app
                    .read(cx)
                    .engine
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &engine));
                if same_session {
                    this.bulk_delete_report(confirmed, total, stopped, cx);
                }
                if same_session && refresh && this.channel_id().is_some() {
                    // The user may be in Messages (or another pane) while a
                    // submitted DELETE settles. Refresh the cached library
                    // without changing the current pane or Messages filter.
                    this.load_library(cx);
                } else {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_transfer_dialog(
        &mut self,
        kind: TransferKind,
        entries: Vec<DriveEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.shared.path.clone() else {
            return;
        };
        let source_folder = path.current().clone();
        self.close_new_folder(cx);
        // The dialog reads this view, which is being changed until this returns.
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            if !view.read(cx).access_overview_active(cx) && !window.has_active_dialog(cx) {
                open_transfer_picker(view, kind, source_folder, path, entries, window, cx);
            }
        });
    }

    pub(super) fn start_library_transfer(
        &mut self,
        kind: TransferKind,
        source_folder: DriveFolder,
        entries: Vec<DriveEntry>,
        destination: DriveFolder,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        if !self.library_mutation_allowed(cx) {
            return;
        }
        let state = self.app.read(cx);
        if state.mode.demo {
            let mut succeeded = 0usize;
            let mut failed = 0usize;
            for entry in &entries {
                let ok = match kind {
                    TransferKind::Move => self.demo_library.move_item(
                        &source_folder.item_id,
                        &entry.id,
                        &destination.item_id,
                    ),
                    TransferKind::Copy => self.demo_library.copy_item(
                        &source_folder.item_id,
                        &entry.id,
                        &destination.item_id,
                    ),
                };
                if ok {
                    succeeded += 1;
                } else {
                    failed += 1;
                }
            }
            let notice = if failed == 0 {
                let key = match kind {
                    TransferKind::Move => "shared_tab.moved_count",
                    TransferKind::Copy => "shared_tab.copied_count",
                };
                tr_with(key, &[("count", &succeeded.to_string())])
            } else if succeeded == 0 {
                tr("shared_tab.name_conflict")
            } else {
                tr_with(
                    "shared_tab.transfer_partial",
                    &[
                        ("succeeded", &succeeded.to_string()),
                        ("failed", &failed.to_string()),
                        ("reason", &tr("shared_tab.name_conflict")),
                    ],
                )
            };
            self.app
                .update(cx, |state, cx| state.raise_notice(notice, None, cx));
            self.load_library(cx);
            return;
        }
        let Some(engine) = state.engine.clone() else {
            self.notice = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        if kind == TransferKind::Move {
            self.shared.invalidate_library_generation();
        }
        let operation = self.shared.generation;
        self.shared.mutation_running = Some(operation);
        self.shared.clear_edit();
        cx.notify();
        let receiver = runtime::spawn(async move {
            let mut succeeded = 0usize;
            let mut failed = 0usize;
            let mut first_error = None;
            for entry in entries {
                let result = match kind {
                    TransferKind::Move => {
                        engine
                            .move_library_item(&source_folder, &entry, &destination)
                            .await
                    }
                    TransferKind::Copy => engine.copy_library_item(&entry, &destination).await,
                };
                match result {
                    Ok(()) => succeeded += 1,
                    Err(error) => {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some(library_mutation_error(&error));
                        }
                    }
                }
            }
            (succeeded, failed, first_error)
        });
        cx.spawn(async move |this, cx| {
            let (succeeded, failed, first_error) = match receiver.await {
                Ok(result) => result,
                Err(_) => (0, 1, Some(tr("shared_tab.change_unconfirmed"))),
            };
            this.update(cx, |this, cx| {
                let notice = if failed == 0 {
                    let key = match kind {
                        TransferKind::Move => "shared_tab.moved_count",
                        TransferKind::Copy => "shared_tab.copied_count",
                    };
                    tr_with(key, &[("count", &succeeded.to_string())])
                } else if succeeded == 0 {
                    first_error.unwrap_or_else(|| tr("shared_tab.change_failed"))
                } else {
                    tr_with(
                        "shared_tab.transfer_partial",
                        &[
                            ("succeeded", &succeeded.to_string()),
                            ("failed", &failed.to_string()),
                            (
                                "reason",
                                &first_error.unwrap_or_else(|| tr("shared_tab.change_failed")),
                            ),
                        ],
                    )
                };
                this.app
                    .update(cx, |state, cx| state.raise_notice(notice, None, cx));
                if this.shared.mutation_running == Some(operation) {
                    this.shared.mutation_running = None;
                }
                if kind == TransferKind::Move && this.channel_id().is_some() {
                    this.load_library(cx);
                } else {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn change_library_item(
        &mut self,
        entry: DriveEntry,
        change: LibraryChange,
        cx: &mut Context<Self>,
    ) {
        let folder = self.shared.path.as_ref().map(|path| path.current().clone());
        let Some(folder) = folder
            .filter(|folder| self.library_mutation_allowed(cx) && entry.can_modify_in(folder))
        else {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("shared_tab.item_changed"), None, cx)
            });
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            let (library, parent) = (&mut self.demo_library, &folder.item_id);
            let succeeded = match change {
                LibraryChange::Rename(name) => library.rename_item(parent, &entry.id, &name),
                LibraryChange::Delete => library.delete_item(parent, &entry.id),
                LibraryChange::Color(color) => library.set_folder_color(parent, &entry.id, color),
            };
            if !succeeded {
                self.notice = Some(tr("shared_tab.change_failed"));
            }
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            self.notice = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        self.shared.invalidate_library_generation();
        let operation = self.shared.generation;
        self.shared.mutation_running = Some(operation);
        self.shared.clear_edit();
        cx.notify();
        let changed_folder = entry.is_folder().then(|| entry.folder());
        let target = folder.clone();
        let receiver = runtime::spawn(async move {
            let name = match &change {
                LibraryChange::Rename(name) => Some(name.as_str()),
                LibraryChange::Delete => None,
                LibraryChange::Color(color) => {
                    return engine
                        .set_library_folder_color(&target, &entry, *color)
                        .await;
                }
            };
            engine.change_library_item(&target, &entry, name).await
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(library_mutation_error(&error)),
                Err(_) => Err(tr("shared_tab.change_unconfirmed")),
            };
            this.update(cx, |this, cx| {
                if let Err(reason) = outcome {
                    this.app
                        .update(cx, |state, cx| state.raise_notice(reason, None, cx));
                }
                // A user can navigate while Graph is working. Return from the changed
                // subtree to its parent, even if the outcome is uncertain; a breadcrumb
                // or cached listing from before the operation is no longer authoritative.
                if this
                    .shared
                    .finish_mutation(operation, &folder, changed_folder.as_ref())
                    && this.channel_id().is_some()
                {
                    this.load_library(cx);
                } else {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn finish_change(
        &mut self,
        folder: &DriveFolder,
        outcome: Result<(), String>,
        failure: &str,
        cx: &mut Context<Self>,
    ) {
        if let Err(reason) = outcome {
            self.notice = Some(format!("{failure}: {reason}"));
        }
        let still_open = self
            .shared
            .path
            .as_ref()
            .is_some_and(|path| path.current() == folder);
        if still_open {
            // The name the user is typing for another new folder stays.
            let names_folder = self.shared.new_folder_open && self.shared.rename_entry.is_none();
            self.load_library(cx);
            self.shared.new_folder_open = names_folder;
        } else {
            cx.notify();
        }
    }

    /// As in Teams it gets a standard name, a number when that is taken, and opens in the browser.
    fn create_library_document(
        &mut self,
        kind: OfficeFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self.new_item_folder(cx) else {
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let (name, bytes) = (kind.file_name(), kind.blank());
        if demo {
            self.demo_library
                .add_file_copy(&folder.item_id, name, bytes.len() as u64);
            self.finish_change(&folder, Ok(()), "", cx);
            return;
        }
        let Some(engine) = engine else {
            self.notice = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        self.shared.uploads_running += 1;
        cx.notify();
        let target = folder.clone();
        let receiver = runtime::spawn(async move {
            engine
                .upload_to_library(&target, name, &bytes, true, |_| {})
                .await
                .map_err(|error| library_mutation_error(&error))
        });
        cx.spawn_in(window, async move |this, cx| {
            let created = receiver
                .await
                .unwrap_or_else(|error| Err(short_error(&error)));
            this.update_in(cx, |this, window, cx| {
                if let Ok(file) = &created {
                    app_base::open_link::open_url(cx, &file.web_url);
                }
                let outcome = UploadOutcome::Done(created.map(|_| ()));
                this.finish_upload(&folder, name, outcome, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn new_item_folder(&self, cx: &App) -> Option<DriveFolder> {
        let path = self.shared.path.as_ref()?;
        self.library_mutation_allowed(cx)
            .then(|| path.current().clone())
    }

    fn ask_for_library_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(folder) = self.new_item_folder(cx) {
            open_new_link_dialog(cx.entity(), folder, window, cx);
        }
    }

    fn create_library_link(
        &mut self,
        folder: DriveFolder,
        file_name: String,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.library_mutation_allowed(cx) {
            self.notice = Some(tr("shared_tab.change_running"));
            cx.notify();
            return;
        }
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        self.shared.uploads_running += 1;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let source = UploadSource::Loaded(Arc::new(bytes));
            let target = folder.clone();
            let outcome =
                Self::upload_new(&this, engine, demo, target, &file_name, source, None, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.finish_upload(&folder, &file_name, outcome, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn pick_upload(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.mutation_running.is_some() || self.app.read(cx).mode.read_only {
            return;
        }
        let Some(target) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                this.update_in(cx, |this, window, cx| {
                    let still_current = this
                        .shared
                        .path
                        .as_ref()
                        .is_some_and(|path| path.current() == &target);
                    if still_current {
                        this.upload_paths(paths, window, cx);
                    } else {
                        this.app.update(cx, |state, cx| {
                            state.raise_notice(tr("shared_tab.item_changed"), None, cx)
                        });
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(super) fn upload_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A drop or a previously opened file picker can bypass the row
        // command dispatcher. Never start a new upload behind this panel.
        if self.access_overview_active(cx) {
            self.show_notice(&tr("shared_tab.access_upload_blocked"), cx);
            return;
        }
        if self.shared.mutation_running.is_some() {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("shared_tab.change_running"), None, cx)
            });
            return;
        }
        if self.app.read(cx).mode.read_only {
            self.app.update(cx, |state, cx| {
                state.raise_notice(
                    tr("conversation.notice.read_only_nothing_changed"),
                    None,
                    cx,
                )
            });
            return;
        }
        if self.pane != ChannelPane::Shared || self.shared.scope != SharedScope::Library {
            return;
        }
        let Some(folder) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let batch = (paths.len() > 1).then(|| self.next_upload_batch());
        for path in paths {
            self.shared.uploads_running += 1;
            let (folder, engine) = (folder.clone(), engine.clone());
            cx.spawn_in(window, async move |this, cx| {
                let looked_up = path.clone();
                let is_folder = cx
                    .background_executor()
                    .spawn(async move {
                        std::fs::symlink_metadata(looked_up).is_ok_and(|found| found.is_dir())
                    })
                    .await;
                if is_folder {
                    Self::upload_folder(&this, engine, demo, folder, path, batch, cx).await;
                    return;
                }
                let name = display_name(&path);
                let loaded = cx
                    .background_executor()
                    .spawn(async move { read_attachment(&path) })
                    .await;
                let outcome = match loaded {
                    Err(reason) => UploadOutcome::Done(Err(reason)),
                    Ok(file) => {
                        let source = UploadSource::Loaded(Arc::new(file.bytes));
                        let target = folder.clone();
                        Self::upload_new(&this, engine, demo, target, &name, source, batch, cx)
                            .await
                    }
                };
                this.update_in(cx, |this, window, cx| {
                    this.finish_upload(&folder, &name, outcome, window, cx)
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn finish_upload(
        &mut self,
        folder: &DriveFolder,
        name: &str,
        outcome: UploadOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shared.uploads_running = self.shared.uploads_running.saturating_sub(1);
        match outcome {
            UploadOutcome::Conflict(conflict) => {
                if self.shared.uploads_running == 0 {
                    self.finish_change(folder, Ok(()), "", cx);
                }
                self.queue_upload_conflict(conflict, window, cx);
            }
            UploadOutcome::Done(result) => {
                let failure = tr_with("conversation.shared.not_uploaded", &[("name", name)]);
                if self.shared.uploads_running == 0 || result.is_err() {
                    self.finish_change(folder, result, &failure, cx);
                } else {
                    cx.notify();
                }
            }
        }
    }

    fn next_upload_batch(&mut self) -> u64 {
        self.shared.upload_batches += 1;
        self.shared.upload_batches
    }

    /// Counts as one running upload when it starts, and as one more for each of its files.
    async fn upload_folder(
        this: &WeakEntity<Self>,
        engine: Option<Arc<Engine>>,
        demo: bool,
        folder: DriveFolder,
        path: PathBuf,
        batch: Option<u64>,
        cx: &mut AsyncWindowContext,
    ) {
        let name = display_name(&path);
        let tree = cx
            .background_executor()
            .spawn(async move { folder_tree(&path) })
            .await;
        let started = match tree {
            Ok(tree) => Self::folder_in(this, engine.clone(), demo, &folder, &tree.name, cx)
                .await
                .map(|root| (tree, root)),
            Err(reason) => Err(reason),
        };
        let (tree, root) = match started {
            Ok(started) => started,
            Err(reason) => {
                this.update(cx, |this, cx| {
                    this.shared.uploads_running = this.shared.uploads_running.saturating_sub(1);
                    let failure = tr_with("conversation.shared.not_uploaded", &[("name", &name)]);
                    this.finish_change(&folder, Err(reason), &failure, cx);
                })
                .ok();
                return;
            }
        };
        let Ok(batch) = this.update(cx, |this, cx| {
            this.shared.uploads_running += tree.files.len();
            cx.notify();
            batch.unwrap_or_else(|| this.next_upload_batch())
        }) else {
            return;
        };
        let batch = Some(batch);
        let mut missing = tree.left_out;
        let mut problem = None;
        let mut targets = HashMap::from([(Vec::new(), root)]);
        for below in tree.folders {
            let Some((name, above)) = below.split_last() else {
                continue;
            };
            let Some(parent) = targets.get(above).cloned() else {
                missing += 1;
                continue;
            };
            match Self::folder_in(this, engine.clone(), demo, &parent, name, cx).await {
                Ok(created) => {
                    targets.insert(below, created);
                }
                Err(reason) => {
                    missing += 1;
                    problem.get_or_insert(reason);
                }
            }
        }
        for file in tree.files {
            let outcome = match targets.get(&file.folders).cloned() {
                Some(target) => {
                    let source = UploadSource::InFolder(file.source);
                    let engine = engine.clone();
                    Self::upload_new(this, engine, demo, target, &file.name, source, batch, cx)
                        .await
                }
                None => UploadOutcome::Done(Err(tr("shared_tab.change_failed"))),
            };
            let open = this.update_in(cx, |this, window, cx| {
                this.shared.uploads_running = this.shared.uploads_running.saturating_sub(1);
                match outcome {
                    UploadOutcome::Conflict(conflict) => {
                        this.queue_upload_conflict(conflict, window, cx)
                    }
                    UploadOutcome::Done(Err(reason)) => {
                        missing += 1;
                        problem.get_or_insert(reason);
                    }
                    UploadOutcome::Done(Ok(())) => {}
                }
                cx.notify();
            });
            if open.is_err() {
                return;
            }
        }
        this.update(cx, |this, cx| {
            this.shared.uploads_running = this.shared.uploads_running.saturating_sub(1);
            let outcome = if missing == 0 && problem.is_none() {
                Ok(())
            } else {
                Err(problem.unwrap_or_else(|| tr("shared_tab.folder_left_out")))
            };
            let failure = tr_with(
                "shared_tab.folder_incomplete",
                &[("name", &name), ("count", &missing.to_string())],
            );
            this.finish_change(&folder, outcome, &failure, cx);
        })
        .ok();
    }

    /// The folder of this name, a new one when there is none.
    async fn folder_in(
        this: &WeakEntity<Self>,
        engine: Option<Arc<Engine>>,
        demo: bool,
        parent: &DriveFolder,
        name: &str,
        cx: &mut AsyncWindowContext,
    ) -> Result<DriveFolder, String> {
        let parent = parent.clone();
        let name = name.to_owned();
        if demo {
            return this
                .update(cx, |this, _| {
                    let library = &mut this.demo_library;
                    let entry = library
                        .find_item(&parent.item_id, &name)
                        .unwrap_or_else(|| library.create_folder(&parent.item_id, &name));
                    existing_folder(entry)
                })
                .unwrap_or_else(|error| Err(short_error(&error)));
        }
        let Some(engine) = engine else {
            return Err(tr("conversation.notice.not_connected"));
        };
        let receiver = runtime::spawn(async move {
            let failed = |error| library_mutation_error(&error);
            let find = || engine.find_library_item(&parent, &name);
            if let Some(entry) = find().await.map_err(failed)? {
                return existing_folder(entry);
            }
            match engine.create_library_folder(&parent, &name, false).await {
                Ok(created) => Ok(created.folder()),
                Err(error) if is_name_conflict_error(&error) => match find().await {
                    Ok(Some(entry)) => existing_folder(entry),
                    Ok(None) => Err(failed(error)),
                    Err(error) => Err(failed(error)),
                },
                Err(error) => Err(failed(error)),
            }
        });
        receiver
            .await
            .unwrap_or_else(|error| Err(short_error(&error)))
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_new(
        this: &WeakEntity<Self>,
        engine: Option<Arc<Engine>>,
        demo: bool,
        folder: DriveFolder,
        file_name: &str,
        source: UploadSource,
        batch: Option<u64>,
        cx: &mut AsyncWindowContext,
    ) -> UploadOutcome {
        let file_name = file_name.to_owned();
        if demo {
            return this
                .update(cx, |this, _| {
                    let library = &mut this.demo_library;
                    match library.find_item(&folder.item_id, &file_name) {
                        Some(existing) => UploadOutcome::Conflict(PendingUploadConflict {
                            folder,
                            file_name,
                            source,
                            existing,
                            batch,
                        }),
                        None => {
                            library.add_file(&folder.item_id, &file_name, source.size());
                            UploadOutcome::Done(Ok(()))
                        }
                    }
                })
                .unwrap_or_else(|error| UploadOutcome::Done(Err(short_error(&error))));
        }
        let Some(engine) = engine else {
            return UploadOutcome::Done(Err(tr("conversation.notice.not_connected")));
        };
        let receiver = runtime::spawn(async move {
            let failed = |error| library_mutation_error(&error);
            let find = || engine.find_library_item(&folder, &file_name);
            let mut existing = find().await.map_err(failed)?;
            if existing.is_none() {
                let bytes = source.read().await?;
                match engine
                    .upload_to_library(&folder, &file_name, &bytes, false, |_| {})
                    .await
                {
                    Ok(_) => return Ok(None),
                    Err(error) if is_name_conflict_error(&error) => {
                        existing = find().await.map_err(failed)?;
                        if existing.is_none() {
                            return Err(failed(error));
                        }
                    }
                    Err(error) => return Err(failed(error)),
                }
            }
            Ok(existing.map(|existing| PendingUploadConflict {
                folder,
                file_name,
                source,
                existing,
                batch,
            }))
        });
        match receiver.await {
            Ok(Ok(Some(conflict))) => UploadOutcome::Conflict(conflict),
            Ok(result) => UploadOutcome::Done(result.map(|_| ())),
            Err(error) => UploadOutcome::Done(Err(short_error(&error))),
        }
    }

    fn queue_upload_conflict(
        &mut self,
        conflict: PendingUploadConflict,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shared.pending_upload_conflicts.push_back(conflict);
        self.open_next_upload_conflict(window, cx);
    }

    fn answer_upload_conflict(
        &mut self,
        conflict: PendingUploadConflict,
        answer: ConflictAnswer,
        for_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.access_overview_active(cx) {
            // Access cannot open with a visible upload conflict. Any retained
            // answer is stale, including Skip and its batch-wide consent.
            self.shared.upload_conflict_open = false;
            if self.app.read(cx).mode.read_only {
                self.open_next_upload_conflict(window, cx);
                return;
            }
            self.shared.access_overview = None;
            self.shared.upload_conflict_open = true;
            confirm_upload_conflict(cx.entity(), conflict, window, cx);
            cx.notify();
            return;
        }
        if let Some(batch) = conflict.batch.filter(|_| for_all) {
            self.shared.batch_answers.insert(batch, answer);
        }
        match answer {
            ConflictAnswer::Skip => self.dismiss_upload_conflict(window, cx),
            ConflictAnswer::Copy => self.resolve_upload_conflict(conflict, false, window, cx),
            ConflictAnswer::Replace => self.resolve_upload_conflict(conflict, true, window, cx),
        }
    }

    fn dismiss_upload_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shared.upload_conflict_open = false;
        self.open_next_upload_conflict(window, cx);
        cx.notify();
    }

    fn open_next_upload_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.upload_conflict_open || self.app.read(cx).mode.read_only {
            return;
        }
        // Also after the user went to another folder: the file is not uploaded without an answer.
        while let Some(conflict) = self.shared.pending_upload_conflicts.pop_front() {
            self.shared.cancel_selected_archive();
            let answer = (conflict.batch)
                .and_then(|batch| self.shared.batch_answers.get(&batch).copied())
                .filter(|answer| {
                    *answer != ConflictAnswer::Replace || !conflict.existing.is_folder()
                });
            match answer {
                Some(ConflictAnswer::Skip) => {}
                Some(answer) => {
                    // The original upload already has explicit batch consent.
                    self.shared.access_overview = None;
                    cx.notify();
                    let replace = answer == ConflictAnswer::Replace;
                    self.resolve_upload_conflict(conflict, replace, window, cx);
                    return;
                }
                None => {
                    // An existing upload now needs visible consent, never behind Access.
                    self.shared.access_overview = None;
                    self.shared.upload_conflict_open = true;
                    confirm_upload_conflict(cx.entity(), conflict, window, cx);
                    cx.notify();
                    return;
                }
            }
        }
    }

    fn resolve_upload_conflict(
        &mut self,
        conflict: PendingUploadConflict,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shared.upload_conflict_open = false;
        if self.app.read(cx).mode.read_only {
            self.open_next_upload_conflict(window, cx);
            return;
        }
        if self.access_overview_active(cx) {
            // A stale dialog command cannot start a write behind Access. Ask
            // again in the visible conflict dialog instead of replaying consent.
            self.shared.access_overview = None;
            self.shared.upload_conflict_open = true;
            confirm_upload_conflict(cx.entity(), conflict, window, cx);
            cx.notify();
            return;
        }
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            let size = conflict.source.size();
            let outcome = if replace {
                if self.demo_library.replace_file(
                    &conflict.folder.item_id,
                    &conflict.existing.id,
                    conflict.existing.e_tag.as_deref(),
                    size,
                ) {
                    Ok(())
                } else if let Some(fresh) = self
                    .demo_library
                    .find_item(&conflict.folder.item_id, &conflict.file_name)
                {
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(tr("shared_tab.item_changed"), None, cx)
                    });
                    self.queue_upload_conflict(
                        PendingUploadConflict {
                            existing: fresh,
                            batch: None,
                            ..conflict
                        },
                        window,
                        cx,
                    );
                    return;
                } else {
                    Err(tr("shared_tab.item_changed"))
                }
            } else {
                self.demo_library.add_file_copy(
                    &conflict.folder.item_id,
                    &conflict.file_name,
                    size,
                );
                Ok(())
            };
            let failure = tr_with(
                "conversation.shared.not_uploaded",
                &[("name", &conflict.file_name)],
            );
            self.finish_change(&conflict.folder, outcome, &failure, cx);
            self.open_next_upload_conflict(window, cx);
            return;
        }
        let Some(engine) = engine else {
            let failure = tr_with(
                "conversation.shared.not_uploaded",
                &[("name", &conflict.file_name)],
            );
            self.finish_change(
                &conflict.folder,
                Err(tr("conversation.notice.not_connected")),
                &failure,
                cx,
            );
            self.open_next_upload_conflict(window, cx);
            return;
        };
        self.shared.uploads_running += 1;
        cx.notify();
        let conflict_clone = conflict.clone();
        cx.spawn_in(window, async move |this, cx| {
            enum ResolveOutcome {
                Done(Result<(), String>),
                AskAgain(PendingUploadConflict),
            }
            let receiver = runtime::spawn(async move {
                let conflict = conflict_clone;
                let bytes = match conflict.source.read().await {
                    Ok(bytes) => bytes,
                    Err(reason) => return ResolveOutcome::Done(Err(reason)),
                };
                let (target, file_name) = (&conflict.folder, &conflict.file_name);
                if replace {
                    match engine
                        .replace_library_file(target, &conflict.existing, &bytes, |_| {})
                        .await
                    {
                        Ok(_) => ResolveOutcome::Done(Ok(())),
                        Err(error) if is_item_changed_error(&error) => {
                            match engine.find_library_item(target, file_name).await {
                                Ok(Some(fresh)) => {
                                    ResolveOutcome::AskAgain(PendingUploadConflict {
                                        existing: fresh,
                                        batch: None,
                                        ..conflict
                                    })
                                }
                                Ok(None) => {
                                    ResolveOutcome::Done(Err(tr("shared_tab.item_changed")))
                                }
                                Err(lookup_err) => {
                                    ResolveOutcome::Done(Err(library_mutation_error(&lookup_err)))
                                }
                            }
                        }
                        Err(error) => ResolveOutcome::Done(Err(library_mutation_error(&error))),
                    }
                } else {
                    match engine
                        .upload_to_library(target, file_name, &bytes, true, |_| {})
                        .await
                    {
                        Ok(_) => ResolveOutcome::Done(Ok(())),
                        Err(error) => ResolveOutcome::Done(Err(library_mutation_error(&error))),
                    }
                }
            });
            let outcome = match receiver.await {
                Ok(outcome) => outcome,
                Err(error) => ResolveOutcome::Done(Err(short_error(&error))),
            };
            this.update_in(cx, |this, window, cx| {
                this.shared.uploads_running = this.shared.uploads_running.saturating_sub(1);
                match outcome {
                    ResolveOutcome::AskAgain(fresh_conflict) => {
                        this.app.update(cx, |state, cx| {
                            state.raise_notice(tr("shared_tab.item_changed"), None, cx)
                        });
                        this.queue_upload_conflict(fresh_conflict, window, cx);
                    }
                    ResolveOutcome::Done(result) => {
                        let failure = tr_with(
                            "conversation.shared.not_uploaded",
                            &[("name", &conflict.file_name)],
                        );
                        this.finish_change(&conflict.folder, result, &failure, cx);
                        this.open_next_upload_conflict(window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

fn scroll_all_rows(rows: &ScrollHandle, scroll: MessageScroll, page_overlap: Pixels) {
    let step = (rows.bounds().size.height - page_overlap).max(px(0.));
    let (top, end) = (rows.offset().y, -rows.max_offset().y);
    let target = match scroll {
        MessageScroll::PageUp => top + step,
        MessageScroll::PageDown => top - step,
        MessageScroll::Top => px(0.),
        MessageScroll::Bottom => end,
    };
    rows.set_offset(point(px(0.), target.max(end).min(px(0.))));
}

fn is_storyline(tab: &ChannelTabRecord) -> bool {
    tab.definition_id
        .eq_ignore_ascii_case(state::storyline::STORYLINE_APP_ID)
}

fn tab_menu(
    popup: PopupMenu,
    app: &Entity<AppState>,
    conversation_id: &str,
    tab: &ChannelTabRecord,
) -> PopupMenu {
    let entry =
        |label: &str,
         glyph: IconName,
         open: fn(Entity<AppState>, String, ChannelTabRecord, &mut Window, &mut App)| {
            let (app, conversation_id, tab) =
                (app.clone(), conversation_id.to_owned(), tab.clone());
            PopupMenuItem::new(tr(label))
                .icon(menu_icon(glyph))
                .on_click(move |_, window, cx| {
                    open(
                        app.clone(),
                        conversation_id.clone(),
                        tab.clone(),
                        window,
                        cx,
                    )
                })
        };
    let link = tab.open_url.clone();
    popup
        .item(entry(
            "chat_tabs.rename",
            IconName::Pencil,
            open_rename_tab_dialog,
        ))
        .when_some(link, |popup, url| {
            popup.item(
                PopupMenuItem::new(tr("common.copy_link"))
                    .icon(menu_icon(IconName::Link))
                    .on_click(move |_, _, cx| app_ui_kit::render::hooks::copy_link(&url, cx)),
            )
        })
        .item(entry(
            "chat_tabs.remove",
            IconName::Trash,
            confirm_remove_tab,
        ))
}

/// A file keeps its extension when it is renamed, as in Teams: without it nothing opens the file.
fn split_extension(entry: &DriveEntry) -> (&str, &str) {
    match entry.name.rfind('.') {
        Some(dot) if dot > 0 && !entry.is_folder() => entry.name.split_at(dot),
        _ => (&entry.name, ""),
    }
}

fn build_internet_shortcut(url: &str, name: &str) -> Result<(String, Vec<u8>), &'static str> {
    let url = url.trim();
    let web_address = url::Url::parse(url)
        .is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.has_host());
    if !web_address || url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("shared_tab.new_link_invalid_url");
    }
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || trimmed.chars().any(char::is_control)
    {
        return Err("shared_tab.new_link_invalid_name");
    }
    let file_name = if trimmed.to_ascii_lowercase().ends_with(".url") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.url")
    };
    let body = format!("[InternetShortcut]\r\nURL={url}\r\n");
    Ok((file_name, body.into_bytes()))
}

fn open_new_link_dialog(
    view: Entity<ConversationView>,
    folder: DriveFolder,
    window: &mut Window,
    cx: &mut App,
) {
    let url_input = localized_input(|| tr("shared_tab.new_link_url"), window, cx);
    let name_input = localized_input(|| tr("shared_tab.new_link_name"), window, cx);
    let error_state: Entity<Option<String>> = cx.new(|_| None);
    let first_input = url_input.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let url_for_submit = url_input.clone();
        let name_for_submit = name_input.clone();
        let err_for_submit = error_state.clone();
        let err_text = error_state.read(cx).clone();
        let view_for_submit = view.clone();
        let folder_for_submit = folder.clone();
        let submit = move |window: &mut Window, cx: &mut App| -> bool {
            if view_for_submit.read(cx).access_overview_active(cx) {
                return false;
            }
            let url = url_for_submit.read(cx).value().to_string();
            let name = name_for_submit.read(cx).value().to_string();
            match build_internet_shortcut(&url, &name) {
                Ok((file_name, bytes)) => {
                    window.close_dialog(cx);
                    view_for_submit.update(cx, |view, cx| {
                        view.create_library_link(
                            folder_for_submit.clone(),
                            file_name,
                            bytes,
                            window,
                            cx,
                        );
                    });
                    false
                }
                Err(key) => {
                    err_for_submit.update(cx, |slot, cx| {
                        *slot = Some(tr(key));
                        cx.notify();
                    });
                    false
                }
            }
        };
        let on_click = submit.clone();
        let on_enter = submit;
        let cancel_view = view.clone();
        let escape_view = view.clone();
        let cancel = Button::new("library-new-link-cancel")
            .label(tr("common.cancel"))
            .on_click(move |_, window, cx| {
                if !cancel_view.read(cx).access_overview_active(cx) {
                    window.close_dialog(cx);
                }
            });
        let confirm = Button::new("library-new-link-create")
            .label(tr("common.save"))
            .primary()
            .on_click(move |_, window, cx| {
                on_click(window, cx);
            });
        dialog
            .title(tr("shared_tab.new_link_title"))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(gpui_kit::component::input::Input::new(&url_input))
                    .child(gpui_kit::component::input::Input::new(&name_input))
                    .children(err_text.map(|msg| {
                        read_news("new-link-problem", msg)
                            .text_size(theme::text_small())
                            .text_color(theme::red_soft())
                    })),
            )
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(move |_, window, cx| on_enter(window, cx))
            .on_cancel(move |_, _, cx| !escape_view.read(cx).access_overview_active(cx))
    });
    first_input.update(cx, |input, cx| input.focus(window, cx));
}

impl ConversationView {
    fn open_version_history(
        &mut self,
        index: usize,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.access_overview_active(cx) || window.has_active_dialog(cx) {
            return;
        }
        let Some(entry) = self.library_entry(index, generation) else {
            return;
        };
        if entry.is_folder() {
            return;
        }
        let Some(folder) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        let can_restore = self.library_mutation_allowed(cx) && entry.can_modify_in(&folder);
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());

        let view = cx.entity();
        if demo {
            let versions = self.demo_library.item_versions(&folder.item_id, &entry.id);
            let dialog = cx.new(|_| VersionHistoryDialog {
                view,
                folder,
                entry: entry.clone(),
                can_restore,
                loading: false,
                versions: Ok(versions),
            });
            open_version_history_dialog(dialog, entry, window, cx);
            return;
        }

        let Some(engine) = engine else {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("conversation.notice.not_connected"), None, cx)
            });
            return;
        };

        let dialog = cx.new(|_| VersionHistoryDialog {
            view,
            folder,
            entry: entry.clone(),
            can_restore,
            loading: true,
            versions: Ok(Vec::new()),
        });
        open_version_history_dialog(dialog.clone(), entry.clone(), window, cx);

        let receiver = runtime::spawn(async move { engine.library_item_versions(&entry).await });
        cx.spawn(async move |_, cx| {
            let outcome = match receiver.await {
                Ok(Ok(versions)) => Ok(versions),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(_) => Err(tr("shared_tab.change_failed")),
            };
            dialog.update(cx, |dialog, cx| {
                dialog.loading = false;
                dialog.versions = outcome;
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_library_version(
        &mut self,
        folder: DriveFolder,
        entry: DriveEntry,
        version_id: String,
        cx: &mut Context<Self>,
    ) {
        if !self.library_mutation_allowed(cx) || !entry.can_modify_in(&folder) {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("shared_tab.item_changed"), None, cx)
            });
            return;
        }
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            if self
                .demo_library
                .restore_item_version(&folder.item_id, &entry.id, &version_id)
            {
                self.app.update(cx, |state, cx| {
                    state.raise_notice(
                        tr_with("shared_tab.version_restored", &[("id", &version_id)]),
                        None,
                        cx,
                    )
                });
            } else {
                self.app.update(cx, |state, cx| {
                    state.raise_notice(tr("shared_tab.change_failed"), None, cx)
                });
            }
            self.load_library(cx);
            return;
        }

        let Some(engine) = engine else {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("conversation.notice.not_connected"), None, cx)
            });
            return;
        };

        self.shared.invalidate_library_generation();
        let operation = self.shared.generation;
        self.shared.mutation_running = Some(operation);
        cx.notify();

        let target = folder.clone();
        let restore_id = version_id.clone();
        let receiver = runtime::spawn(async move {
            engine
                .restore_library_item_version(&target, &entry, &restore_id)
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(library_mutation_error(&error)),
                Err(_) => Err(tr("shared_tab.change_unconfirmed")),
            };
            this.update(cx, |this, cx| {
                match outcome {
                    Ok(()) => this.app.update(cx, |state, cx| {
                        state.raise_notice(
                            tr_with("shared_tab.version_restored", &[("id", &version_id)]),
                            None,
                            cx,
                        )
                    }),
                    Err(reason) => this
                        .app
                        .update(cx, |state, cx| state.raise_notice(reason, None, cx)),
                }
                if this.shared.finish_mutation(operation, &folder, None)
                    && this.channel_id().is_some()
                {
                    this.load_library(cx);
                } else {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

struct VersionHistoryDialog {
    view: Entity<ConversationView>,
    folder: DriveFolder,
    entry: DriveEntry,
    can_restore: bool,
    loading: bool,
    versions: Result<Vec<DriveItemVersion>, String>,
}

impl Render for VersionHistoryDialog {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.loading {
            return read_text("versions-loading", tr("shared_tab.version_history_loading"))
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .into_any_element();
        }
        let versions = match &self.versions {
            Ok(versions) => versions,
            Err(error) => {
                return read_news("versions-problem", error.clone())
                    .text_size(theme::text_small())
                    .text_color(theme::red_soft())
                    .into_any_element();
            }
        };
        if versions.is_empty() {
            return read_news("versions-empty", tr("shared_tab.version_history_empty"))
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .into_any_element();
        }

        let mut list = v_flex()
            .max_h(px(320.))
            .overflow_y_scrollbar()
            .gap_2()
            .rounded_md()
            .bg(theme::surface())
            .p_2();

        for (index, version) in versions.iter().enumerate() {
            let is_current = index == 0;
            let mut title = tr_with("shared_tab.version_label", &[("id", &version.id)]);
            if is_current {
                title = format!("{title} - {}", tr("shared_tab.version_current"));
            }

            let mut meta_parts = Vec::new();
            if let Some(modified) = version.modified_at {
                meta_parts.push(app_base::format::quote_time_label(modified));
            }
            if let Some(actor) = version.modified_by.as_deref()
                && !actor.is_empty()
            {
                meta_parts.push(actor.to_owned());
            }
            if let Some(size) = version.size {
                meta_parts.push(app_base::format::file_size_label(size));
            }
            let meta = meta_parts.join(" · ");

            let mut actions = h_flex().gap_1().flex_shrink_0();
            // The newest version is the file itself, and Graph gives its content only there.
            let (view, entry) = (self.view.clone(), self.entry.clone());
            let earlier = (!is_current).then(|| version.clone());
            actions = actions.child(
                Button::new(("version-download", index))
                    .ghost()
                    .label(tr("shared_tab.version_download"))
                    .on_click(move |_, _, cx| {
                        view.update(cx, |view, cx| {
                            view.download_library_version(&entry, earlier.as_ref(), cx)
                        });
                    }),
            );
            if !is_current && self.can_restore {
                let (view, folder, entry, version_id) = (
                    self.view.clone(),
                    self.folder.clone(),
                    self.entry.clone(),
                    version.id.clone(),
                );
                actions = actions.child(
                    Button::new(("version-restore", index))
                        .ghost()
                        .label(tr("shared_tab.version_restore"))
                        .on_click(move |_, window, cx| {
                            confirm_restore_version(
                                view.clone(),
                                folder.clone(),
                                entry.clone(),
                                version_id.clone(),
                                window,
                                cx,
                            );
                        }),
                );
            }

            let mut info = v_flex().min_w_0().flex_1().gap_0p5().child(
                div()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child(title),
            );
            if !meta.is_empty() {
                info = info.child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(meta),
                );
            }

            let row = h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .p_2()
                .rounded_sm()
                .child(info)
                .child(actions);
            list = list.child(row);
        }

        list.into_any_element()
    }
}

fn open_version_history_dialog(
    dialog_entity: Entity<VersionHistoryDialog>,
    entry: DriveEntry,
    window: &mut Window,
    cx: &mut App,
) {
    let title = tr_with("shared_tab.version_history_title", &[("name", &entry.name)]);
    let web_url = entry.web_url.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let view = dialog_entity.read(cx).view.clone();
        let mut footer = DialogFooter::new();
        if !web_url.is_empty() {
            let sharepoint_url = web_url.clone();
            let open_view = view.clone();
            footer = footer.child(
                Button::new("version-history-sharepoint")
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .label(tr("shared_tab.open_sharepoint"))
                    .on_click(move |_, _, cx| {
                        if !open_view.read(cx).access_overview_active(cx) {
                            app_base::open_link::open_url(cx, &sharepoint_url);
                        }
                    }),
            );
        }
        let close_view = view.clone();
        let okay_view = view.clone();
        footer = footer.child(
            Button::new("version-history-close")
                .label(tr("common.close"))
                .on_click(move |_, window, cx| {
                    if !close_view.read(cx).access_overview_active(cx) {
                        window.close_dialog(cx);
                    }
                }),
        );

        dialog
            .title(title.clone())
            .width(px(520.))
            .child(dialog_entity.clone())
            .footer(footer)
            .on_ok(move |_, window, cx| {
                if okay_view.read(cx).access_overview_active(cx) {
                    return false;
                }
                window.close_dialog(cx);
                true
            })
            .on_cancel(move |_, _, cx| !view.read(cx).access_overview_active(cx))
    });
}

fn confirm_restore_version(
    view: Entity<ConversationView>,
    folder: DriveFolder,
    entry: DriveEntry,
    version_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    if view.read(cx).access_overview_active(cx) {
        return;
    }
    let title = tr_with(
        "shared_tab.version_restore_title",
        &[("id", &version_id), ("name", &entry.name)],
    );
    let body = tr("shared_tab.version_restore_body");
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (view, folder, entry, version_id) = (
            view.clone(),
            folder.clone(),
            entry.clone(),
            version_id.clone(),
        );
        let cancel_view = view.clone();
        let escape_view = view.clone();
        let cancel = Button::new("version-cancel-restore")
            .label(tr("common.cancel"))
            .on_click(move |_, window, cx| {
                if !cancel_view.read(cx).access_overview_active(cx) {
                    window.close_dialog(cx);
                }
            });
        let confirm = Button::new("version-confirm-restore")
            .label(tr("shared_tab.version_restore"))
            .primary()
            .on_click(move |_, window, cx| {
                if view.read(cx).access_overview_active(cx) {
                    return;
                }
                window.close_dialog(cx);
                window.close_dialog(cx);
                view.update(cx, |view, cx| {
                    view.restore_library_version(
                        folder.clone(),
                        entry.clone(),
                        version_id.clone(),
                        cx,
                    )
                });
            });
        alert
            .title(title.clone())
            .description(body.clone())
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| !escape_view.read(cx).access_overview_active(cx))
    });
}

impl ConversationView {
    fn open_share_dialog(
        &mut self,
        index: usize,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ShareLinkDialog>> {
        let Some(entry) = self.library_entry(index, generation) else {
            return None;
        };
        if !self.library_mutation_allowed(cx)
            || self.covered
            || self.shared.upload_conflict_open
            || window.has_active_dialog(cx)
        {
            return None;
        }
        let (Some(folder), Some(conversation)) = (
            self.shared.path.as_ref().map(|path| path.current().clone()),
            self.conversation_id(),
        ) else {
            return None;
        };
        let state = self.app.read(cx);
        if !state.shown {
            return None;
        }
        let guard = if state.mode.demo {
            None
        } else {
            let Some(guard) = state
                .engine
                .as_ref()
                .and_then(|engine| engine.access_overview_guard())
            else {
                return None;
            };
            Some(guard)
        };
        let context = FolderArchiveContext {
            conversation,
            folder,
            entry: entry.clone(),
            index,
            generation,
            org_epoch: state.org_visibility_epoch(),
            demo: state.mode.demo,
            engine: state.engine.as_ref().map(Arc::downgrade),
        };
        let account = state.account.clone();
        let store = Arc::downgrade(&state.store);
        let view = cx.entity();
        let dialog = cx.new(|_| ShareLinkDialog {
            view,
            context,
            account,
            store,
            guard,
            focus: None,
            link_type: ShareLinkType::View,
            link_scope: ShareLinkScope::Organization,
            step: ShareStep::Choosing,
        });
        open_share_link_dialog(dialog.clone(), entry, window, cx);
        dialog.update(cx, |dialog, cx| {
            dialog.focus = window.focused(cx);
        });
        Some(dialog)
    }
}

struct ShareLinkDialog {
    view: Entity<ConversationView>,
    context: FolderArchiveContext,
    account: store::account::Account,
    store: Weak<store::Store>,
    guard: Option<teams_core::SessionEpochGuard>,
    focus: Option<FocusHandle>,
    link_type: ShareLinkType,
    link_scope: ShareLinkScope,
    step: ShareStep,
}

enum ShareStep {
    Choosing,
    Creating,
    /// The link of the settings that are chosen now.
    Created(String),
    Failed(String),
}

impl ShareLinkDialog {
    fn owns_dialog(&self, window: &mut Window, cx: &mut App) -> bool {
        window.has_active_dialog(cx)
            && self
                .focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window) || focus.contains_focused(window, cx))
    }

    fn can_close(&self, window: &mut Window, cx: &mut App) -> bool {
        !matches!(self.step, ShareStep::Creating) && self.owns_dialog(window, cx)
    }

    fn current(&self, cx: &App) -> bool {
        let view = self.view.read(cx);
        let state = view.app.read(cx);
        view.folder_archive_context_matches(&self.context, cx)
            && view.library_mutation_allowed(cx)
            && state.account == self.account
            && self.store.ptr_eq(&Arc::downgrade(&state.store))
            && (self.context.demo || self.guard.as_ref().is_some_and(|guard| guard.is_current()))
    }

    /// A link that is there already belongs to other settings, so it goes.
    fn choose(&mut self, change: impl FnOnce(&mut Self), cx: &mut Context<Self>) {
        if !matches!(self.step, ShareStep::Creating) {
            change(self);
            self.step = ShareStep::Choosing;
            cx.notify();
        }
    }

    fn create_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.step, ShareStep::Creating)
            || !self.owns_dialog(window, cx)
            || !self.current(cx)
        {
            return;
        }
        let (link_type, link_scope) = (self.link_type, self.link_scope);
        let view = self.view.read(cx);
        let state = view.app.read(cx);
        if state.mode.demo {
            let library = &view.demo_library;
            let url = library.create_sharing_link(&self.context.entry.id, link_type, link_scope);
            self.show_created(url, cx);
            return;
        }
        let Some(engine) = state.engine.clone() else {
            self.step = ShareStep::Failed(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        self.step = ShareStep::Creating;
        cx.notify();
        let entry = self.context.entry.clone();
        let receiver = runtime::spawn(async move {
            engine
                .create_library_sharing_link(&entry, link_type, link_scope)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = receiver.await;
            this.update_in(cx, |dialog, window, cx| {
                if !dialog.current(cx) || !dialog.owns_dialog(window, cx) {
                    // A dismissed/stale Share dialog must not copy a URL or
                    // publish its result into a different foreground context.
                    dialog.step = ShareStep::Failed(tr("shared_tab.change_unconfirmed"));
                    cx.notify();
                    return;
                }
                match outcome {
                    Ok(Ok(url)) => dialog.show_created(url, cx),
                    Ok(Err(error)) => {
                        dialog.step = ShareStep::Failed(share_link_error(&error));
                        cx.notify();
                    }
                    Err(_) => {
                        dialog.step = ShareStep::Failed(tr("shared_tab.change_unconfirmed"));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn show_created(&mut self, url: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
        self.step = ShareStep::Created(url);
        cx.notify();
    }

    fn option(&self, id: &'static str, label: &str, chosen: bool) -> Button {
        Button::new(id)
            .label(tr(label))
            .ghost()
            .selected(chosen)
            .disabled(matches!(self.step, ShareStep::Creating))
    }

    fn scope_option(
        &self,
        id: &'static str,
        label: &str,
        scope: ShareLinkScope,
        cx: &mut Context<Self>,
    ) -> Button {
        self.option(id, label, self.link_scope == scope)
            .on_click(cx.listener(move |dialog, _, window, cx| {
                if dialog.current(cx) && dialog.owns_dialog(window, cx) {
                    dialog.choose(|dialog| dialog.link_scope = scope, cx);
                }
            }))
    }

    fn type_option(
        &self,
        id: &'static str,
        label: &str,
        link_type: ShareLinkType,
        cx: &mut Context<Self>,
    ) -> Button {
        self.option(id, label, self.link_type == link_type)
            .on_click(cx.listener(move |dialog, _, window, cx| {
                if dialog.current(cx) && dialog.owns_dialog(window, cx) {
                    dialog.choose(|dialog| dialog.link_type = link_type, cx);
                }
            }))
    }
}

fn share_link_error(error: &teams_core::Error) -> String {
    match error {
        teams_core::Error::Graph(graph::Error::SharingDenied(_) | graph::Error::Upload(_)) => {
            short_error(error)
        }
        other => library_mutation_error(other),
    }
}

impl Render for ShareLinkDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let creating = matches!(self.step, ShareStep::Creating);
        let row = || h_flex().gap_1().items_center().flex_wrap();
        let options = v_flex()
            .gap_2()
            .rounded_md()
            .bg(theme::surface())
            .p_3()
            .child(
                row()
                    .child(self.scope_option(
                        "share-scope-organization",
                        "shared_tab.share_scope_org",
                        ShareLinkScope::Organization,
                        cx,
                    ))
                    .child(self.scope_option(
                        "share-scope-anyone",
                        "shared_tab.share_scope_anyone",
                        ShareLinkScope::Anonymous,
                        cx,
                    )),
            )
            .child(
                row()
                    .child(self.type_option(
                        "share-role-view",
                        "shared_tab.share_role_view",
                        ShareLinkType::View,
                        cx,
                    ))
                    .child(self.type_option(
                        "share-role-edit",
                        "shared_tab.share_role_edit",
                        ShareLinkType::Edit,
                        cx,
                    )),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("share-create-link")
                        .primary()
                        .label(tr("shared_tab.share_create_link"))
                        .disabled(creating)
                        .loading(creating)
                        .on_click(
                            cx.listener(|dialog, _, window, cx| dialog.create_link(window, cx)),
                        ),
                ),
            );
        let line = |line: Stateful<Div>, color: Hsla| {
            line.text_size(theme::text_small()).text_color(color)
        };
        let result = match &self.step {
            ShareStep::Choosing | ShareStep::Creating => None,
            ShareStep::Failed(reason) => {
                let problem = read_news("share-problem", reason.clone());
                Some(line(problem, theme::red_soft()).into_any_element())
            }
            ShareStep::Created(url) => {
                let copied = url.clone();
                let copy = CopyButton::new(COPY_SHARE_LINK, url.clone());
                let news = copy.news();
                Some(
                    v_flex()
                        .gap_1()
                        .child(line(
                            read_news("share-created", tr("shared_tab.share_link_created")),
                            theme::text_muted(),
                        ))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .rounded_md()
                                .bg(theme::surface())
                                .p_2()
                                .child(
                                    line(read_text("share-url", url.clone()), theme::text_muted())
                                        .min_w_0()
                                        .flex_1()
                                        .truncate(),
                                )
                                .child(
                                    Button::new(COPY_SHARE_LINK)
                                        .ghost()
                                        .label(copy.label(tr("common.copy_link")))
                                        .accessibility_label(tr("common.copy_link"))
                                        .on_click(cx.listener(move |dialog, _, window, cx| {
                                            if dialog.current(cx) && dialog.owns_dialog(window, cx)
                                                && matches!(&dialog.step, ShareStep::Created(url) if url == &copied)
                                            {
                                                copy.copy(cx);
                                            }
                                        })),
                                )
                                .children(news),
                        )
                        .into_any_element(),
                )
            }
        };
        v_flex().gap_3().child(options).children(result)
    }
}

fn open_share_link_dialog(
    dialog_entity: Entity<ShareLinkDialog>,
    entry: DriveEntry,
    window: &mut Window,
    cx: &mut App,
) {
    let title = tr_with("shared_tab.share_title", &[("name", &entry.name)]);
    let web_url = entry.web_url.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let creating = matches!(dialog_entity.read(cx).step, ShareStep::Creating);
        let mut footer = DialogFooter::new();
        if !web_url.is_empty() {
            let sharepoint_url = web_url.clone();
            let owner = dialog_entity.clone();
            footer = footer.child(
                Button::new("share-open-sharepoint")
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .label(tr("shared_tab.open_sharepoint"))
                    .disabled(creating)
                    .on_click(move |_, window, cx| {
                        if owner.update(cx, |dialog, cx| {
                            dialog.current(cx) && dialog.can_close(window, cx)
                        }) {
                            app_base::open_link::open_url(cx, &sharepoint_url);
                        }
                    }),
            );
        }
        let owner = dialog_entity.clone();
        footer = footer.child(
            Button::new("share-dialog-close")
                .label(tr("common.close"))
                .disabled(creating)
                .on_click(move |_, window, cx| {
                    if owner.update(cx, |dialog, cx| dialog.can_close(window, cx)) {
                        window.close_dialog(cx);
                    }
                }),
        );
        let owner = dialog_entity.clone();
        let cancel_owner = dialog_entity.clone();

        dialog
            .title(title.clone())
            .width(px(500.))
            .close_button(!creating)
            .overlay_closable(!creating)
            .child(dialog_entity.clone())
            .footer(footer)
            .on_ok(move |_, window, cx| owner.update(cx, |dialog, cx| dialog.can_close(window, cx)))
            .on_cancel(move |_, window, cx| {
                cancel_owner.update(cx, |dialog, cx| dialog.can_close(window, cx))
            })
    });
}

fn confirm_delete(
    view: Entity<ConversationView>,
    entry: DriveEntry,
    window: &mut Window,
    cx: &mut App,
) {
    let title = tr_with("shared_tab.delete_title", &[("name", &entry.name)]);
    let body = tr("shared_tab.delete_body");
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (view, entry) = (view.clone(), entry.clone());
        let cancel = Button::new("library-cancel-delete")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new("library-confirm-delete")
            .label(tr("common.delete"))
            .danger()
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                view.update(cx, |view, cx| {
                    view.change_library_item(entry.clone(), LibraryChange::Delete, cx)
                });
            });
        alert
            .title(title.clone())
            .description(body.clone())
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
    });
}

fn confirm_bulk_delete(
    view: Entity<ConversationView>,
    plan: BulkDeletePlan,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("{} ({})?", tr("common.delete"), plan.files.len());
    let body = tr("shared_tab.bulk_delete_body");
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (view, plan) = (view.clone(), plan.clone());
        let cancel = Button::new("library-cancel-bulk-delete")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new("library-confirm-bulk-delete")
            .label(tr("common.delete"))
            .danger()
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                view.update(cx, |view, cx| view.start_bulk_delete(plan.clone(), cx));
            });
        alert
            .title(title.clone())
            .description(body.clone())
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
    });
}

fn access_sharepoint_url(raw: &str) -> Option<String> {
    session::trusted_url::library_sharepoint_browser_url(raw)
}

fn access_requires_confirmation(change: PermissionChange, is_self: bool) -> bool {
    change == PermissionChange::Remove || is_self
}

fn access_mutation_key(result: PermissionMutationResult, change: PermissionChange) -> &'static str {
    match result {
        PermissionMutationResult::Applied => access_applied_key(change),
        PermissionMutationResult::Unconfirmed => "shared_tab.access_mutation_unconfirmed",
        PermissionMutationResult::Refused(reason) => access_refusal_key(reason),
    }
}

fn access_applied_key(change: PermissionChange) -> &'static str {
    if change == PermissionChange::Remove {
        "shared_tab.access_removed_grant"
    } else {
        "shared_tab.access_updated_grant"
    }
}
fn access_refusal_key(reason: PermissionMutationRefusal) -> &'static str {
    match reason {
        PermissionMutationRefusal::Forbidden => "shared_tab.access_mutation_forbidden",
        PermissionMutationRefusal::Changed => "shared_tab.access_mutation_changed",
        PermissionMutationRefusal::Unproven => "shared_tab.access_mutation_unproven",
        PermissionMutationRefusal::Stopped => "shared_tab.access_mutation_stopped",
        PermissionMutationRefusal::Unsupported => "shared_tab.access_unavailable",
        PermissionMutationRefusal::Unavailable => "shared_tab.access_unavailable",
    }
}

fn access_overview_error_key(error: AccessOverviewError) -> &'static str {
    match error {
        AccessOverviewError::Denied | AccessOverviewError::Unauthorized => {
            "shared_tab.access_denied"
        }
        AccessOverviewError::Changed | AccessOverviewError::Stopped => "shared_tab.access_changed",
        AccessOverviewError::Limit => "shared_tab.access_limit",
        _ => "shared_tab.access_unavailable",
    }
}

fn demo_access_overview() -> LibraryAccessOverview {
    LibraryAccessOverview {
        permissions: vec![
            AccessPermission {
                roles: vec![AccessRole::Read],
                principals: vec![AccessPrincipal {
                    kind: AccessPrincipalKind::Person,
                    display_name: Some("Alex Demo".into()),
                }],
                link: None,
                origin: AccessOrigin::Unknown,
                mutation: None,
            },
            AccessPermission {
                roles: vec![AccessRole::Write],
                principals: vec![AccessPrincipal {
                    kind: AccessPrincipalKind::Group,
                    display_name: Some("Project Demo Team".into()),
                }],
                link: None,
                origin: AccessOrigin::Unknown,
                mutation: None,
            },
            AccessPermission {
                roles: vec![AccessRole::Read],
                principals: vec![],
                link: Some(AccessLink {
                    scope: AccessLinkScope::Organization,
                    kind: AccessLinkType::View,
                    prevents_download: Some(true),
                }),
                origin: AccessOrigin::Unknown,
                mutation: None,
            },
            AccessPermission {
                roles: vec![AccessRole::Unknown],
                principals: vec![],
                link: None,
                origin: AccessOrigin::Unknown,
                mutation: None,
            },
        ],
    }
}

fn confirm_upload_conflict(
    view: Entity<ConversationView>,
    conflict: PendingUploadConflict,
    window: &mut Window,
    cx: &mut App,
) {
    let title = tr_with(
        "shared_tab.upload_conflict_title",
        &[("name", &conflict.file_name)],
    );
    let is_folder = conflict.existing.is_folder();
    let body = if is_folder {
        tr_with(
            "shared_tab.upload_conflict_folder_body",
            &[("name", &conflict.file_name)],
        )
    } else {
        tr("shared_tab.upload_conflict_body")
    };
    let for_all = Rc::new(Cell::new(false));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let answer = |answer: ConflictAnswer| {
            let (view, conflict, for_all) = (view.clone(), conflict.clone(), for_all.clone());
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |view, cx| {
                    view.answer_upload_conflict(conflict.clone(), answer, for_all.get(), window, cx)
                });
            }
        };
        let button = |id, label, choice| {
            let answer = answer(choice);
            Button::new(id).label(label).on_click(move |_, window, cx| {
                window.close_dialog(cx);
                answer(window, cx);
            })
        };
        let mut footer = DialogFooter::new()
            .child(button(
                "library-upload-conflict-cancel",
                tr("common.cancel"),
                ConflictAnswer::Skip,
            ))
            .child(button(
                "library-upload-conflict-copy",
                tr("shared_tab.upload_a_copy"),
                ConflictAnswer::Copy,
            ));
        if !is_folder {
            footer = footer.child(
                button(
                    "library-upload-conflict-replace",
                    tr("shared_tab.replace"),
                    ConflictAnswer::Replace,
                )
                .primary(),
            );
        }
        let same_answer = conflict.batch.map(|_| {
            let toggled = for_all.clone();
            Checkbox::new("library-upload-conflict-for-all")
                .label(tr("shared_tab.same_for_all"))
                .checked(for_all.get())
                .on_click(move |checked: &bool, window, _| {
                    toggled.set(*checked);
                    window.refresh();
                })
        });
        let skip = answer(ConflictAnswer::Skip);
        alert
            .title(title.clone())
            .description(body.clone())
            .children(same_answer)
            .footer(footer)
            .on_cancel(move |_, window, cx| {
                // This dialog closes after the return, so the next one opens later.
                let skip = skip.clone();
                window.defer(cx, move |window, cx| skip(window, cx));
                true
            })
            .on_ok(|_, _, _| false)
    });
}

fn existing_folder(entry: DriveEntry) -> Result<DriveFolder, String> {
    if entry.is_folder() {
        Ok(entry.folder())
    } else {
        Err(tr("shared_tab.name_conflict"))
    }
}

fn is_name_conflict_error(error: &teams_core::Error) -> bool {
    matches!(
        error,
        teams_core::Error::Graph(graph::Error::Session(session::Error::Api {
            status: 409,
            ..
        }))
    )
}

fn is_item_changed_error(error: &teams_core::Error) -> bool {
    matches!(
        error,
        teams_core::Error::Graph(graph::Error::LibraryItemChanged)
            | teams_core::Error::Graph(graph::Error::Session(session::Error::Api {
                status: 404 | 412,
                ..
            }))
    )
}

pub(super) fn library_mutation_error(error: &teams_core::Error) -> String {
    tr(library_mutation_error_key(error))
}

enum LibraryChange {
    Rename(String),
    Delete,
    Color(u8),
}

fn library_mutation_error_key(error: &teams_core::Error) -> &'static str {
    match error {
        teams_core::Error::Graph(graph::Error::Session(session::Error::WriteInterrupted(_))) => {
            "shared_tab.change_unconfirmed"
        }
        teams_core::Error::Graph(graph::Error::Session(session::Error::Api {
            status,
            body,
            ..
        })) => {
            let code = body
                .pointer("/error/code")
                .and_then(serde_json::Value::as_str);
            match (*status, code) {
                (0 | 408 | 500..=599, _) => "shared_tab.change_unconfirmed",
                (423, _) | (_, Some("resourceLocked" | "locked")) => "shared_tab.item_locked",
                (401 | 403, _) | (_, Some("accessDenied")) => "shared_tab.permission_denied",
                (404 | 412, _) => "shared_tab.item_changed",
                (409, _) => "shared_tab.name_conflict",
                _ => "shared_tab.change_failed",
            }
        }
        teams_core::Error::Graph(graph::Error::LibraryItemChanged) => "shared_tab.item_changed",
        teams_core::Error::Graph(graph::Error::LibraryNameTaken) => "shared_tab.name_conflict",
        teams_core::Error::Graph(graph::Error::LibraryMutationUnconfirmed) => {
            "shared_tab.change_unconfirmed"
        }
        _ => "shared_tab.change_failed",
    }
}

fn posts_label_of(kind: ChannelKind) -> String {
    match kind {
        ChannelKind::Threads => tr("conversation.header.conversation"),
        ChannelKind::Posts => tr("conversation.tab.posts"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use crate::sidebar_model::ChannelKind;
    use crate::views::shared_tab::SharedCommand;

    use super::{DriveEntry, Listing, SharedState, sorted_entries};
    use crate::demo_library::DemoLibrary;

    #[test]
    fn access_confirmation_covers_every_removal_and_any_own_access_change() {
        use super::{PermissionChange, access_requires_confirmation};
        assert!(access_requires_confirmation(
            PermissionChange::Remove,
            false
        ));
        for change in [
            PermissionChange::Read,
            PermissionChange::Write,
            PermissionChange::Remove,
        ] {
            assert!(access_requires_confirmation(change, true));
        }
        assert!(!access_requires_confirmation(PermissionChange::Read, false));
        assert!(!access_requires_confirmation(
            PermissionChange::Write,
            false
        ));
    }

    #[test]
    fn access_sharepoint_fallback_is_only_original_trusted_web_host() {
        use super::access_sharepoint_url;
        assert!(
            access_sharepoint_url(
                "https://tenant.sharepoint.com/sites/demo/Shared%20Documents/file.docx"
            )
            .is_some()
        );
        for bad in [
            "http://tenant.sharepoint.com/x",
            "https://tenant.sharepoint.com.evil.example/x",
            "https://user@tenant.sharepoint.com/x",
            "https://tenant.sharepoint.com:443/x",
            "https://sharepoint.com/x",
            "https://sub.tenant.sharepoint.com/x",
            "https://tenant.sharepoint.com\\evil",
        ] {
            assert!(access_sharepoint_url(bad).is_none());
        }
    }

    #[test]
    fn shared_message_actions_reject_stale_hidden_and_replaced_rows() {
        use super::{MessageFilter, SharedContent, SharedItem, SharedScope};
        let item = |id: &str, url: &str| SharedItem {
            message_id: id.into(),
            author: "Test".into(),
            post_label: String::new(),
            created_at: chrono::Utc::now(),
            content: SharedContent::Link(url.into()),
        };
        let mut state = SharedState {
            scope: SharedScope::Messages,
            ..Default::default()
        };
        let first = item("one", "https://example.com/first");
        let second = item("two", "https://example.com/second");
        state.set_items(vec![first.clone(), second.clone()]);
        let initial = state.message_generation;
        assert_eq!(state.message_item(0, initial), Some(&first));
        state.set_items(vec![first.clone(), second.clone()]);
        assert_eq!(state.message_generation, initial);
        state.set_query("second".into());
        assert!(state.message_item(0, initial).is_none());
        let filtered = state.message_generation;
        assert!(state.message_item(0, filtered).is_none());
        assert_eq!(state.message_item(1, filtered), Some(&second));
        state.set_filter(MessageFilter::Files);
        assert!(state.message_item(1, filtered).is_none());
        assert!(state.message_item(1, state.message_generation).is_none());
        state.set_filter(MessageFilter::All);
        state.close_search();
        let before_refresh = state.message_generation;
        state.set_items(vec![second.clone(), first.clone()]);
        assert!(state.message_item(0, before_refresh).is_none());
        assert_eq!(
            state.message_item(0, state.message_generation),
            Some(&second)
        );
        state.scope = SharedScope::Library;
        assert!(state.message_item(0, state.message_generation).is_none());
    }

    fn library() -> SharedState {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        SharedState {
            listing: Listing::Ready(sorted_entries(demo.children(&root.id))),
            ..Default::default()
        }
    }

    #[test]
    fn bulk_delete_selection_requires_exact_current_writable_files() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let mut entries = demo.children(&root.id);
        let file = entries.iter().find(|e| !e.is_folder()).unwrap().clone();
        let folder = entries.iter().find(|e| e.is_folder()).unwrap().clone();
        entries = vec![file.clone(), folder];
        let mut state = SharedState {
            listing: Listing::Ready(entries),
            path: Some(super::LibraryPath::new(super::Crumb {
                name: root.name.clone(),
                folder: root.folder(),
                web_url: root.web_url.clone(),
            })),
            ..Default::default()
        };
        state.selected.insert(0);
        assert_eq!(state.selected_mutable_files(0), Some(vec![file.clone()]));
        state.selected.insert(1);
        assert!(state.selected_mutable_files(0).is_none());
        state.selected.remove(&1);
        state.set_query("not-a-match".into());
        state.selected.insert(0);
        assert!(state.selected_mutable_files(state.generation).is_none());
        state.close_search();
        state.selected.insert(0);
        let Listing::Ready(entries) = &mut state.listing else {
            unreachable!()
        };
        entries[0].e_tag = None;
        assert!(state.selected_mutable_files(state.generation).is_none());
    }

    #[test]
    fn bulk_delete_context_changes_cancel_the_pending_batch() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let mut state = library();
        let token = Arc::new(AtomicBool::new(false));
        state.bulk_delete_cancel = Some(super::BulkDeleteCancellation {
            flag: token.clone(),
            engine: super::Weak::new(),
        });
        state.set_query("changed".into());
        assert!(token.load(Ordering::Acquire));
        let next = Arc::new(AtomicBool::new(false));
        state.bulk_delete_cancel = Some(super::BulkDeleteCancellation {
            flag: next.clone(),
            engine: super::Weak::new(),
        });
        drop(state);
        assert!(next.load(Ordering::Acquire));
    }

    #[test]
    fn bulk_delete_completion_refreshes_cached_folder_without_clearing_messages_filter() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let parent = root.folder();
        let mut state = SharedState {
            scope: super::SharedScope::Messages,
            query: "message filter".into(),
            path: Some(super::LibraryPath::new(super::Crumb {
                name: root.name.clone(),
                folder: parent.clone(),
                web_url: root.web_url.clone(),
            })),
            mutation_running: Some(42),
            ..Default::default()
        };
        assert!(!state.finish_bulk_delete(41, &parent));
        assert_eq!(state.mutation_running, Some(42));
        assert!(
            state.finish_bulk_delete(42, &parent),
            "matching cached folder must refresh off-pane"
        );
        assert_eq!(state.scope, super::SharedScope::Messages);
        assert_eq!(state.query, "message filter");
        assert!(state.mutation_running.is_none());
        state.mutation_running = Some(43);
        state.path = None;
        assert!(
            state.finish_bulk_delete(43, &parent),
            "pending root load must be invalidated"
        );
        state.mutation_running = Some(44);
        let other = demo.root("other", "Other");
        state.path = Some(super::LibraryPath::new(super::Crumb {
            name: other.name.clone(),
            folder: other.folder(),
            web_url: other.web_url.clone(),
        }));
        assert!(!state.finish_bulk_delete(44, &parent));
        assert_eq!(state.query, "message filter");
    }

    #[gpui_kit::test]
    fn bulk_delete_leaving_selection_or_engine_event_cancels_pending_token(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{ChannelPane, ConversationView};
        use crate::app_state::{AppEvent, AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, WindowOptions};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let token = Arc::new(AtomicBool::new(false));
                view.shared.bulk_delete_cancel = Some(super::BulkDeleteCancellation {
                    flag: token.clone(),
                    engine: super::Weak::new(),
                });
                let app = view.app.clone();
                app.update(cx, |state, _| state.selection = None);
                view.on_app_event(&app, &AppEvent::Selection, window, cx);
                assert!(token.load(Ordering::Acquire));

                let next = Arc::new(AtomicBool::new(false));
                view.shared.bulk_delete_cancel = Some(super::BulkDeleteCancellation {
                    flag: next.clone(),
                    engine: super::Weak::new(),
                });
                view.enter_draft(window, cx);
                assert!(next.load(Ordering::Acquire));

                let changed = Arc::new(AtomicBool::new(false));
                view.shared.bulk_delete_cancel = Some(super::BulkDeleteCancellation {
                    flag: changed.clone(),
                    engine: super::Weak::new(),
                });
                view.on_app_event(&app, &AppEvent::EngineReady, window, cx);
                assert!(changed.load(Ordering::Acquire));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_is_copied_into_a_folder_picked_in_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        use super::{ChannelPane, ConversationView, TransferKind};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};
        use std::sync::Arc;
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (root, folder, file) = visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                view.load_library(cx);
                let root = (view.demo_library.root("demo-channel-1-1", "General")).folder();
                let entries = view.demo_library.children(&root.item_id);
                let folder = entries.iter().find(|entry| entry.is_folder());
                let file = entries.iter().find(|entry| !entry.is_folder());
                let (folder, file) = (folder.unwrap().clone(), file.unwrap().clone());
                view.open_transfer_dialog(TransferKind::Copy, vec![file.clone()], window, cx);
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("demo listing not ready")
                };
                let index = listed.iter().position(|entry| entry.id == file.id).unwrap();
                let generation = view.shared.generation;
                // The picker is deferred; opening Access first must suppress
                // that pending picker before the next frame.
                view.open_access_overview(index, generation, window, cx);
                assert!(view.access_overview_active(cx));
                (root, folder, file)
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            view.update(cx, |view, cx| {
                view.run_shared(SharedCommand::CloseAccessOverview, window, cx);
                view.open_transfer_dialog(TransferKind::Copy, vec![file.clone()], window, cx);
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(window.has_active_dialog(cx));
            window.render_frame(cx);
        });
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("demo listing not ready")
                };
                let index = listed.iter().position(|entry| entry.id == file.id).unwrap();
                let generation = view.shared.generation;
                // A retained row action must not cover an already open picker.
                view.run_shared(SharedCommand::AccessOverview(index, generation), window, cx);
                assert!(!view.access_overview_active(cx));
                // The lower-level admission likewise refuses while the
                // picker owns the dialog. Dismiss it before opening Access.
                view.open_access_overview(index, generation, window, cx);
                assert!(!view.access_overview_active(cx));
                assert!(window.has_active_dialog(cx));
                window.close_dialog(cx);
                assert!(!window.has_active_dialog(cx));
                view.open_access_overview(index, generation, window, cx);
                assert!(view.access_overview_active(cx));
                // Retained picker callbacks are now refused by the
                // independent mutation admission even without a dialog.
                for kind in [TransferKind::Copy, TransferKind::Move] {
                    view.start_library_transfer(
                        kind,
                        root.clone(),
                        vec![file.clone()],
                        folder.folder(),
                        cx,
                    );
                    assert!(
                        view.demo_library
                            .find_item(&folder.id, &file.name)
                            .is_none()
                    );
                    assert!(
                        view.demo_library
                            .find_item(&root.item_id, &file.name)
                            .is_some()
                    );
                }
                assert!(view.access_overview_active(cx));
                view.run_shared(SharedCommand::CloseAccessOverview, window, cx);
                let entries = vec![file.clone()];
                view.start_library_transfer(TransferKind::Copy, root, entries, folder.folder(), cx);
                assert!((view.demo_library.find_item(&folder.id, &file.name)).is_some());
            });
        });
    }

    #[gpui_kit::test]
    fn a_folder_goes_up_with_its_tree_and_one_answer_stands_for_all(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{ChannelPane, ConflictAnswer, ConversationView};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};
        use std::sync::Arc;
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let directory = tempfile::tempdir().unwrap();
        let docs = directory.path().join("Docs");
        std::fs::create_dir_all(docs.join("Sub")).unwrap();
        for file in ["a.txt", "b.txt", "Sub/c.txt"] {
            std::fs::write(docs.join(file), file).unwrap();
        }
        let mut visual = VisualTestContext::from_window(handle, cx);
        let upload = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.upload_paths(vec![docs.clone()], window, cx)
                })
            });
            visual.run_until_parked();
        };
        let root = visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                view.demo_library.root("demo-channel-1-1", "General").id
            })
        });
        visual.run_until_parked();
        upload(&mut visual);
        let files = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                let library = &view.read(cx).demo_library;
                let docs = library.find_item(&root, "Docs").unwrap();
                let sub = library.find_item(&docs.id, "Sub").unwrap();
                (
                    library.children(&docs.id).len(),
                    library.children(&sub.id).len(),
                )
            })
        };
        assert_eq!(files(&mut visual), (3, 1));

        upload(&mut visual);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.shared.uploads_running, 0);
                assert!(view.shared.upload_conflict_open);
                assert_eq!(view.shared.pending_upload_conflicts.len(), 2);
                // The dialog holds the first conflict, two wait.
                let conflict = view.shared.pending_upload_conflicts.pop_front().unwrap();
                view.answer_upload_conflict(conflict, ConflictAnswer::Copy, true, window, cx);
                assert!(view.shared.pending_upload_conflicts.is_empty());
                assert!(!view.shared.upload_conflict_open);
            });
        });
        let (docs_files, sub_files) = files(&mut visual);
        assert_eq!(docs_files + sub_files, 4 + 2, "both that waited are copied");
    }

    #[gpui_kit::test]
    fn escape_in_the_upload_dialog_asks_about_the_next_file(cx: &mut gpui_kit::TestAppContext) {
        use super::{ChannelPane, ConversationView, PendingUploadConflict, UploadSource};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};
        use std::sync::Arc;
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let Listing::Ready(entries) = &view.shared.listing else {
                    panic!("demo listing not ready")
                };
                let index = entries.iter().position(|entry| !entry.is_folder()).unwrap();
                let generation = view.shared.generation;
                view.open_access_overview(index, generation, window, cx);
                assert!(view.access_overview_active(cx));
                let root = view.demo_library.root("demo-channel-1-1", "General");
                let folder = root.folder();
                for name in ["a.docx", "b.docx"] {
                    let existing = view.demo_library.add_file(&folder.item_id, name, 1);
                    let conflict = PendingUploadConflict {
                        folder: folder.clone(),
                        file_name: name.to_owned(),
                        source: UploadSource::Loaded(Arc::new(vec![1])),
                        existing,
                        batch: None,
                    };
                    view.queue_upload_conflict(conflict, window, cx);
                }
                assert_eq!(view.shared.pending_upload_conflicts.len(), 1);
                assert!(view.shared.access_overview.is_none());
                view.open_access_overview(index, generation, window, cx);
                assert!(!view.access_overview_active(cx));
            });
        });
        for (open, waiting) in [(true, 0), (false, 0)] {
            visual.run_until_parked();
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            visual.update(|window, cx| {
                assert_eq!(window.has_active_dialog(cx), open);
                let shared = &view.read(cx).shared;
                assert_eq!(shared.upload_conflict_open, open);
                assert_eq!(shared.pending_upload_conflicts.len(), waiting);
            });
        }
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                use super::ConflictAnswer;
                let root = view.demo_library.root("demo-channel-1-1", "General");
                let folder = root.folder();
                let existing = view
                    .demo_library
                    .find_item(&folder.item_id, "a.docx")
                    .unwrap();
                let before = view.demo_library.children(&folder.item_id).len();
                let conflict = PendingUploadConflict {
                    folder: folder.clone(),
                    file_name: "a.docx".into(),
                    source: UploadSource::Loaded(Arc::new(vec![1])),
                    existing,
                    batch: Some(901),
                };
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("listing")
                };
                let index = listed.iter().position(|entry| !entry.is_folder()).unwrap();
                view.open_access_overview(index, view.shared.generation, window, cx);
                assert!(view.access_overview_active(cx));
                view.shared.batch_answers.insert(901, ConflictAnswer::Copy);
                view.queue_upload_conflict(conflict.clone(), window, cx);
                assert!(!view.access_overview_active(cx));
                assert!(!view.shared.upload_conflict_open);
                assert!(view.shared.pending_upload_conflicts.is_empty());
                assert_eq!(
                    view.demo_library.children(&folder.item_id).len(),
                    before + 1
                );
                // Simulate retained callback arriving while Access is visible:
                // never record a *new* for-all consent or mutate behind Access.
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("listing")
                };
                let index = listed.iter().position(|entry| !entry.is_folder()).unwrap();
                view.open_access_overview(index, view.shared.generation, window, cx);
                assert!(view.access_overview_active(cx));
                let conflict = PendingUploadConflict {
                    batch: Some(902),
                    ..conflict
                };
                view.answer_upload_conflict(
                    conflict.clone(),
                    ConflictAnswer::Copy,
                    true,
                    window,
                    cx,
                );
                assert!(!view.shared.batch_answers.contains_key(&902));
                assert!(!view.access_overview_active(cx));
                assert!(view.shared.upload_conflict_open);
                assert!(view.shared.pending_upload_conflicts.is_empty());
                assert_eq!(
                    view.demo_library.children(&folder.item_id).len(),
                    before + 1
                );
                window.close_dialog(cx);
                view.dismiss_upload_conflict(window, cx);
                view.open_access_overview(index, view.shared.generation, window, cx);
                assert!(view.access_overview_active(cx));
                let conflict = PendingUploadConflict {
                    batch: Some(903),
                    ..conflict
                };
                view.answer_upload_conflict(conflict, ConflictAnswer::Skip, true, window, cx);
                assert!(!view.shared.batch_answers.contains_key(&903));
                assert!(!view.access_overview_active(cx));
                assert!(view.shared.upload_conflict_open);
                assert!(view.shared.pending_upload_conflicts.is_empty());
                assert_eq!(
                    view.demo_library.children(&folder.item_id).len(),
                    before + 1
                );
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        visual.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    }

    #[gpui_kit::test]
    fn bulk_delete_demo_rejects_stale_selection_then_deletes_only_confirmed_files(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{ChannelPane, ConversationView};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, WindowOptions};
        use std::sync::Arc;
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let Listing::Ready(entries) = &view.shared.listing else {
                    panic!("demo listing is not ready")
                };
                let selected: Vec<_> = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| !entry.is_folder())
                    .take(3)
                    .map(|(index, _)| index)
                    .collect();
                assert_eq!(selected.len(), 3);
                let original = entries.clone();
                view.shared.select_file(selected[0], true);
                view.shared.select_file(selected[1], true);
                let stale = view.bulk_delete_plan(view.shared.generation, cx).unwrap();
                // Another selection of the same size is not the confirmed selection.
                view.shared.select_file(selected[1], false);
                view.shared.select_file(selected[2], true);
                view.start_bulk_delete(stale, cx);
                let Listing::Ready(after_stale) = &view.shared.listing else {
                    panic!("demo listing is not ready")
                };
                assert_eq!(after_stale, &original);
                let pre_cover = view.bulk_delete_plan(view.shared.generation, cx).unwrap();
                view.set_covered(true, cx);
                view.set_covered(false, cx);
                view.start_bulk_delete(pre_cover, cx);
                let Listing::Ready(after_cover) = &view.shared.listing else {
                    panic!("demo listing is not ready");
                };
                assert_eq!(after_cover, &original);
                // Leaving and immediately returning to an org cannot revive a
                // confirmation from its earlier foreground epoch, even without rendering.
                let before_org_switch = view.bulk_delete_plan(view.shared.generation, cx).unwrap();
                let app = view.app.clone();
                app.update(cx, |state, cx| state.set_shown(false, cx));
                assert!(view.bulk_delete_plan(view.shared.generation, cx).is_none());
                assert!(!view.bulk_delete_context_matches(&before_org_switch, cx));
                app.update(cx, |state, cx| state.set_shown(true, cx));
                assert!(!view.bulk_delete_context_matches(&before_org_switch, cx));
                view.start_bulk_delete(before_org_switch, cx);
                let Listing::Ready(after_org_switch) = &view.shared.listing else {
                    panic!("demo listing is not ready");
                };
                assert_eq!(after_org_switch, &original);
                let valid = view.bulk_delete_plan(view.shared.generation, cx).unwrap();
                let deleted_ids: Vec<_> =
                    valid.files.iter().map(|entry| entry.id.clone()).collect();
                view.start_bulk_delete(valid, cx);
                let Listing::Ready(after_delete) = &view.shared.listing else {
                    panic!("demo listing is not ready")
                };
                assert_eq!(after_delete.len(), original.len() - 2);
                for entry in &original {
                    assert_eq!(
                        after_delete.iter().any(|current| current.id == entry.id),
                        !deleted_ids.contains(&entry.id)
                    );
                }
            });
        })
        .unwrap();
    }

    #[tokio::test]
    async fn folder_archive_pending_owner_releases_permit_and_rejects_stale_handoffs() {
        use super::{PendingFolderArchive, SharedState};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let flag = Arc::new(AtomicBool::new(false));
        let mut state = SharedState::default();
        let aborted = tokio::spawn(std::future::pending::<()>());
        state.pending_folder_archive = Some(PendingFolderArchive {
            flag: flag.clone(),
            permit: Some(semaphore.clone().try_acquire_owned().unwrap()),
            preparation: Some(aborted.abort_handle()),
            selected: None,
        });
        assert!(semaphore.clone().try_acquire_owned().is_err());
        state.invalidate_library_generation();
        assert!(flag.load(Ordering::Acquire));
        assert!(aborted.await.unwrap_err().is_cancelled());
        let successor = Arc::new(AtomicBool::new(false));
        state.pending_folder_archive = Some(PendingFolderArchive {
            flag: successor.clone(),
            permit: Some(semaphore.clone().try_acquire_owned().unwrap()),
            preparation: None,
            selected: None,
        });
        state.cancel_folder_archive_preparation(&flag);
        assert!(state.take_folder_archive_permit(&flag).is_none());
        assert!(!successor.load(Ordering::Acquire));
        let confirmed = state.take_folder_archive_permit(&successor).unwrap();
        assert!(!successor.load(Ordering::Acquire));
        assert!(semaphore.clone().try_acquire_owned().is_err());
        // Cover or navigation after confirmation must not cancel the
        // AppState-owned download or release its still-held permit.
        state.invalidate_library_generation();
        assert!(!successor.load(Ordering::Acquire));
        assert!(semaphore.clone().try_acquire_owned().is_err());
        drop(confirmed);
        assert!(semaphore.clone().try_acquire_owned().is_ok());
    }

    #[gpui_kit::test]
    fn detached_access_settlement_notifies_only_original_foreground_owner(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{AccessSettlement, PermissionChange, PermissionMutationResult};
        use crate::app_state::{AppState, Mode};
        use gpui_kit::AppContext as _;
        use std::sync::Arc;
        use store::{Store, account::Account};

        struct Offline;
        impl session::Transport for Offline {
            fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(
                &self,
                _: session::App,
                _: bool,
            ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
                panic!("settlement must not open a tab")
            }
            fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
                panic!("settlement must not reload a tab")
            }
            fn diagnose(
                &self,
                _: &'static [session::App],
            ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
                panic!("settlement must not access the browser")
            }
        }

        let session = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(session::Session::with_transport(
                Arc::new(Offline),
                Default::default(),
            ))
            .unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.update(|cx| {
            let engine = Arc::new(teams_core::SyncEngine::new(
                graph::Graph::new(session.clone()),
                store.clone(),
            ));
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.engine = Some(engine.clone());
                state.shown = true;
                state
            });
            app.update(cx, |state, cx| {
                let settlement = AccessSettlement {
                    account: state.account.clone(),
                    store: Arc::downgrade(&store),
                    engine: Arc::downgrade(&engine),
                    org_epoch: state.org_visibility_epoch(),
                    guard: session.epoch_guard(session.cache_key()).unwrap(),
                };
                let original_account = state.account.clone();
                let publish = |handled,
                               result,
                               state: &mut AppState,
                               cx: &mut gpui_kit::Context<AppState>| {
                    settlement.publish_if_unhandled(
                        handled,
                        result,
                        PermissionChange::Remove,
                        state,
                        cx,
                    );
                };
                let unknown = PermissionMutationResult::Unconfirmed;
                // Simulate the completion callback after the original panel
                // disappears. The notice has no file, principal or action.
                assert!(state.notice.is_none());
                publish(true, unknown, state, cx);
                assert!(state.notice.is_none());
                for result in [
                    unknown,
                    PermissionMutationResult::Applied,
                    PermissionMutationResult::Refused(super::PermissionMutationRefusal::Forbidden),
                ] {
                    publish(false, result, state, cx);
                    let notice = state.notice.as_ref().unwrap();
                    assert_eq!(
                        notice.text,
                        crate::i18n::tr(super::access_mutation_key(
                            result,
                            PermissionChange::Remove
                        ))
                    );
                    assert!(notice.action.is_none());
                    state.dismiss_notice(cx);
                }
                state.account = Account::named("other-settlement-test").unwrap();
                publish(false, unknown, state, cx);
                assert!(state.notice.is_none());
                state.account = original_account;
                state.store = Arc::new(Store::open_in_memory().unwrap());
                publish(false, unknown, state, cx);
                assert!(state.notice.is_none());
                state.store = store.clone();
                state.engine = None;
                publish(false, unknown, state, cx);
                assert!(state.notice.is_none());
                state.engine = Some(engine.clone());
                state.set_shown(false, cx);
                publish(false, unknown, state, cx);
                assert!(state.notice.is_none());
                state.shown = true;
                publish(false, unknown, state, cx);
                assert!(state.notice.is_none());
                let new_epoch = AccessSettlement {
                    org_epoch: state.org_visibility_epoch(),
                    ..settlement
                };
                session.end_token_cooldowns();
                new_epoch.publish_if_unhandled(false, unknown, PermissionChange::Remove, state, cx);
                assert!(state.notice.is_none());
            });
        });
    }

    #[gpui_kit::test]
    fn share_dialog_and_manage_access_reject_retained_callbacks(cx: &mut gpui_kit::TestAppContext) {
        use super::{ChannelPane, ConversationView, ShareStep};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};
        use std::sync::Arc;
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            let (dialog, index, generation) = view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("listing")
                };
                let index = listed.iter().position(|entry| !entry.is_folder()).unwrap();
                let generation = view.shared.generation;
                let dialog = view
                    .open_share_dialog(index, generation, window, cx)
                    .unwrap();
                view.open_access_overview(index, generation, window, cx);
                assert!(!view.access_overview_active(cx));
                assert!(
                    view.open_share_dialog(index, generation, window, cx)
                        .is_none()
                );
                (dialog, index, generation)
            });
            dialog.update(cx, |dialog, cx| {
                assert!(dialog.current(cx));
                assert!(dialog.owns_dialog(window, cx));
                dialog.step = ShareStep::Creating;
                assert!(!dialog.can_close(window, cx));
                dialog.step = ShareStep::Choosing;
                dialog.create_link(window, cx);
                assert!(matches!(dialog.step, ShareStep::Created(_)));
                // Retain the old callback, with a not-yet-submitted choice.
                dialog.step = ShareStep::Choosing;
            });
            window.close_dialog(cx);
            view.update(cx, |view, cx| {
                view.open_access_overview(index, generation, window, cx);
                assert!(view.access_overview_active(cx));
                assert!(
                    view.open_share_dialog(index, generation, window, cx)
                        .is_none()
                );
            });
            dialog.update(cx, |dialog, cx| {
                dialog.create_link(window, cx);
                assert!(matches!(dialog.step, ShareStep::Choosing));
            });
            let successor = view.update(cx, |view, cx| {
                view.run_shared(SharedCommand::CloseAccessOverview, window, cx);
                view.open_share_dialog(index, generation, window, cx)
                    .unwrap()
            });
            dialog.update(cx, |dialog, cx| {
                assert!(!dialog.owns_dialog(window, cx));
                assert!(!dialog.can_close(window, cx));
                dialog.create_link(window, cx);
                assert!(matches!(dialog.step, ShareStep::Choosing));
            });
            view.update(cx, |view, _| view.shared.invalidate_library_generation());
            successor.update(cx, |dialog, cx| {
                assert!(!dialog.current(cx));
                dialog.create_link(window, cx);
                assert!(matches!(dialog.step, ShareStep::Choosing));
            });
            window.close_dialog(cx);
        });
    }

    #[gpui_kit::test]
    fn manage_access_demo_changes_and_confirms_removal_through_real_menu(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{
            AccessPanelState, AccessRole, AccessTab, ChannelPane, ConversationView, OfficeFile,
            PermissionChange,
        };
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, Focusable as _, VisualTestContext, WindowOptions};
        use std::sync::Arc;
        use store::Store;
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("listing")
                };
                let index = listed.iter().position(|entry| !entry.is_folder()).unwrap();
                // A normal New Link dialog remains available, and a retained
                // Access command cannot replace it before it is dismissed.
                view.run_shared(SharedCommand::NewLink, window, cx);
                assert!(window.has_active_dialog(cx));
                view.run_shared(
                    SharedCommand::AccessOverview(index, view.shared.generation),
                    window,
                    cx,
                );
                assert!(!view.access_overview_active(cx));
                view.run_shared(SharedCommand::ToggleNewFolder, window, cx);
                assert!(!view.shared.new_folder_open);
                window.close_dialog(cx);
                view.run_shared(
                    SharedCommand::VersionHistory(index, view.shared.generation),
                    window,
                    cx,
                );
                assert!(window.has_active_dialog(cx));
                view.open_access_overview(index, view.shared.generation, window, cx);
                assert!(!view.access_overview_active(cx));
                window.close_dialog(cx);
                view.open_name_input(None, window, cx);
                let input = view.new_folder_input.clone().unwrap();
                input.update(cx, |input, cx| {
                    input.set_value("Unsubmitted folder", window, cx)
                });
                view.run_shared(
                    SharedCommand::AccessOverview(index, view.shared.generation),
                    window,
                    cx,
                );
                assert!(view.access_overview_active(cx));
                // Retained New menu commands cannot open a new dialog or
                // create an Office file behind Manage access.
                let folder = view.shared.path.as_ref().unwrap().current().clone();
                view.run_shared(SharedCommand::NewDocument(OfficeFile::Word), window, cx);
                view.run_shared(SharedCommand::NewLink, window, cx);
                view.run_shared(
                    SharedCommand::VersionHistory(index, view.shared.generation),
                    window,
                    cx,
                );
                view.open_version_history(index, view.shared.generation, window, cx);
                assert!(!window.has_active_dialog(cx));
                assert!(
                    view.demo_library
                        .find_item(&folder.item_id, OfficeFile::Word.file_name())
                        .is_none()
                );
                assert!(view.access_overview_active(cx));
                assert!(!input.read(cx).focus_handle(cx).is_focused(window));
                // A retained Enter handler cannot submit a hidden draft.
                let folder = view.shared.path.as_ref().unwrap().current().clone();
                view.create_folder(cx);
                assert!(
                    view.demo_library
                        .find_item(&folder.item_id, "Unsubmitted folder")
                        .is_none()
                );
                assert!(view.shared.new_folder_open);
                assert_eq!(input.read(cx).value().to_string(), "Unsubmitted folder");
            })
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.render_frame(cx));
        };
        let open_menu = |visual: &mut VisualTestContext| {
            draw(visual);
            let button = visual
                .debug_bounds("access-role-0")
                .expect("mutable demo role");
            visual.simulate_click(button.center(), Default::default());
            visual.run_until_parked();
        };
        let permissions = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                let AccessPanelState::Ready(overview) =
                    &view.read(cx).shared.access_overview.as_ref().unwrap().state
                else {
                    panic!("ready")
                };
                overview.permissions.clone()
            })
        };
        let initial = permissions(&mut visual);
        // Ambiguous displayed name disables both live UI and retained command.
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                let panel = view.shared.access_overview.as_mut().unwrap();
                let AccessPanelState::Ready(overview) = &mut panel.state else {
                    panic!("ready")
                };
                let mut duplicate = overview.permissions[0].clone();
                duplicate.principals[0].display_name = Some("aLEX De\u{200d}mo".into());
                overview.permissions.push(duplicate);
                let flag = panel.cancelled.clone();
                let revision = panel.revision;
                view.run_access_panel(
                    &flag,
                    SharedCommand::AccessChange(0, revision, PermissionChange::Write),
                    window,
                    cx,
                );
                let AccessPanelState::Ready(overview) =
                    &view.shared.access_overview.as_ref().unwrap().state
                else {
                    panic!("ready")
                };
                assert_eq!(overview.permissions[0].roles, vec![AccessRole::Read]);
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("access-role-0").is_none());
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                let AccessPanelState::Ready(overview) =
                    &mut view.shared.access_overview.as_mut().unwrap().state
                else {
                    panic!("ready")
                };
                overview.permissions.pop();
                cx.notify();
            })
        });
        // A pending operation keeps the panel and draft intact on close and Escape.
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                let panel = view.shared.access_overview.as_mut().unwrap();
                panel.state = AccessPanelState::Changing;
                let flag = panel.cancelled.clone();
                view.run_access_panel(&flag, SharedCommand::CloseAccessOverview, window, cx);
                view.run_shared(SharedCommand::CloseAccessOverview, window, cx);
                view.run_access_panel(&flag, SharedCommand::OpenAccessInSharePoint, window, cx);
                assert!(view.escape_access_panel(window, cx));
                assert!(view.access_change_in_flight(cx));
                assert!(view.shared.new_folder_open);
            })
        });
        draw(&mut visual);
        visual.simulate_keystrokes("escape");
        draw(&mut visual);
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert!(view.access_change_in_flight(cx));
                assert!(view.shared.new_folder_open);
                view.shared.access_overview.as_mut().unwrap().state =
                    AccessPanelState::Ready(super::demo_access_overview());
                cx.notify();
            })
        });
        assert!(
            initial
                .iter()
                .all(|permission| permission.mutation.is_none())
        );
        open_menu(&mut visual);
        visual.simulate_keystrokes("down enter");
        visual.run_until_parked();
        let changed = permissions(&mut visual);
        assert_eq!(changed[0].roles, vec![AccessRole::Write]);
        assert_eq!(changed[1..], initial[1..]);
        // Open real Remove dialog, cancel without changing the displayed grant.
        open_menu(&mut visual);
        visual.simulate_keystrokes("down down enter");
        draw(&mut visual);
        visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        let (old_flag, old_ticket) = visual.update(|_, cx| {
            let panel = view.read(cx).shared.access_overview.as_ref().unwrap();
            (
                panel.cancelled.clone(),
                panel.confirmation.clone().expect("first ticket"),
            )
        });
        let cancel = visual.debug_bounds("access-change-cancel").expect("cancel");
        visual.simulate_click(cancel.center(), Default::default());
        draw(&mut visual);
        assert_eq!(permissions(&mut visual), changed);
        visual.update(|_, cx| {
            assert!(
                view.read(cx)
                    .shared
                    .access_overview
                    .as_ref()
                    .unwrap()
                    .confirmation
                    .is_none()
            )
        });
        // Exercise Escape cancellation as a separate prompt.
        open_menu(&mut visual);
        visual.simulate_keystrokes("down down enter");
        draw(&mut visual);
        let escape_ticket = visual.update(|_, cx| {
            view.read(cx)
                .shared
                .access_overview
                .as_ref()
                .unwrap()
                .confirmation
                .clone()
                .unwrap()
        });
        visual.simulate_keystrokes("escape");
        draw(&mut visual);
        visual.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            assert!(
                view.read(cx)
                    .shared
                    .access_overview
                    .as_ref()
                    .unwrap()
                    .confirmation
                    .is_none()
            );
        });
        assert_eq!(permissions(&mut visual), changed);
        // Same action, explicitly confirm. Prior retained tickets can't consume
        // or close this new modal, even with the same row/revision/change.
        open_menu(&mut visual);
        visual.simulate_keystrokes("down down enter");
        draw(&mut visual);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                let current = view
                    .shared
                    .access_overview
                    .as_ref()
                    .unwrap()
                    .confirmation
                    .clone()
                    .unwrap();
                assert!(!current.same(&old_ticket));
                assert!(!current.same(&escape_ticket));
                assert_eq!(
                    view.consume_access_confirmation(&old_flag, &old_ticket, window, cx),
                    (false, false)
                );
                assert_eq!(
                    view.consume_access_confirmation(&old_flag, &escape_ticket, window, cx),
                    (false, false)
                );
                assert!(
                    view.shared
                        .access_overview
                        .as_ref()
                        .unwrap()
                        .confirmation
                        .as_ref()
                        .unwrap()
                        .same(&current)
                );
                assert!(window.has_active_dialog(cx));
            });
        });
        let confirm = visual
            .debug_bounds("access-change-confirm")
            .expect("confirm");
        visual.simulate_click(confirm.center(), Default::default());
        draw(&mut visual);
        assert_eq!(permissions(&mut visual), initial[1..]);
        assert!(visual.debug_bounds("access-role-0").is_none());
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                let panel = view.shared.access_overview.as_ref().unwrap();
                assert!(panel.demo_mutable.is_none());
                assert_eq!(
                    panel.notice.as_deref(),
                    Some(crate::i18n::tr("shared_tab.access_removed_grant").as_str())
                );
                let flag = panel.cancelled.clone();
                view.run_access_panel(
                    &flag,
                    SharedCommand::AccessTab(AccessTab::Groups),
                    window,
                    cx,
                );
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("access-role-0").is_none());
    }

    #[gpui_kit::test]
    fn shared_cache_extends_continuously_and_rejects_stale_rows(cx: &mut gpui_kit::TestAppContext) {
        use super::{
            ChannelPane, ConversationView, INITIAL_SHARED_CACHE_LIMIT, MessageFilter,
            SHARED_CACHE_STEP, SharedScope,
        };
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, ListOffset, VisualTestContext, WindowOptions, px};
        use std::sync::Arc;
        use store::{MessageRecord, Store};
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let timestamp = chrono::Utc::now() + chrono::Duration::days(1);
        let records = (0..=INITIAL_SHARED_CACHE_LIMIT).map(|i| {
            let name = if i == 0 { Some("Older-only.docx".to_owned()) }
                else if i > INITIAL_SHARED_CACHE_LIMIT - 201 { Some(format!("CachePage-{i:05}.docx")) }
                else { None };
            MessageRecord {
                conversation_id: "demo-channel-1-1".into(),
                message_id: format!("cache-test-{i:05}"),
                reply_to_id: None, sender_id: None, sender_name: Some("Synthetic".into()),
                created_at: timestamp, edited_at: None, deleted: false, body_html: "<p>Message</p>".into(),
                attachments_json: name.map(|name| format!(r#"[{{"content_type":"reference","name":"{name}","url":"https://x/{name}","text":null,"size":10}}]"#)).unwrap_or_else(|| "[]".into()),
                reactions_json: "[]".into(), mentions_json: "[]".into(), sender_application_id: None,
                links_json: "[]".into(), subject: None, call_event_json: None, importance: Default::default(),
                shared_in_main: false,
            }
        }).collect::<Vec<_>>();
        store.upsert_messages(&records).unwrap();
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        read_only: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| window.render_frame(cx));
            visual.run_until_parked();
        };
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                view.run_shared(SharedCommand::Scope(SharedScope::Messages), window, cx);
                view.shared.set_filter(MessageFilter::Files);
                view.shared.set_query("CachePage-".into());
                assert_eq!(
                    view.shared.message_cache.scanned,
                    INITIAL_SHARED_CACHE_LIMIT
                );
                assert!(view.shared.message_cache.expandable());
                cx.notify();
            });
        });
        draw(&mut visual);
        draw(&mut visual);
        visual.update(|_, cx| {
            let view = view.read(cx);
            let scroll = view.shared.message_list.scroll();
            assert_eq!(
                scroll.item_count(),
                203,
                "201 file rows, one heading and one tail sentinel"
            );
            assert!(
                scroll.bounds_for_item(201).is_none(),
                "offscreen rows are not measured"
            );
            assert_eq!(view.shared.message_cache.limit, INITIAL_SHARED_CACHE_LIMIT);
        });
        // The existing Page Down, Home and End conversation shortcuts reach
        // this virtual list too; inputs and library scope remain unchanged.
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.scroll_messages(super::MessageScroll::PageDown, cx);
            });
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            assert!(
                view.read(cx)
                    .shared
                    .message_list
                    .scroll()
                    .logical_scroll_top()
                    .item_ix
                    > 0
            );
            view.update(cx, |view, cx| {
                view.scroll_messages(super::MessageScroll::Top, cx);
            });
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            assert_eq!(
                view.read(cx)
                    .shared
                    .message_list
                    .scroll()
                    .logical_scroll_top()
                    .item_ix,
                0
            );
            view.update(cx, |view, cx| {
                view.scroll_messages(super::MessageScroll::Bottom, cx);
            });
        });
        draw(&mut visual);
        draw(&mut visual);
        visual.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.shared.message_cache.pending.is_none());
            assert_eq!(
                view.shared.message_cache.limit,
                INITIAL_SHARED_CACHE_LIMIT + SHARED_CACHE_STEP
            );
            let scroll = view.shared.message_list.scroll();
            assert_eq!(
                scroll.item_count(),
                202,
                "same continuous rows, no end marker"
            );
            assert!(
                scroll.logical_scroll_top().item_ix > 0,
                "expansion kept the scroll position"
            );
            assert!(
                scroll.bounds_for_item(201).is_some(),
                "the last matching file is now visible"
            );
            assert!(
                view.shared
                    .message_items()
                    .iter()
                    .any(|item| item.name() == "Older-only.docx")
            );
            assert!(
                !view
                    .shared
                    .items
                    .iter()
                    .any(|item| item.name() == "Older-only.docx")
            );
        });
        let anchor = visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                let scroll = view.shared.message_list.scroll();
                scroll.scroll_to(ListOffset {
                    item_ix: 50,
                    offset_in_item: px(0.),
                });
                let generation = view.shared.message_generation;
                let source = view.shared.message_items();
                let first = source
                    .iter()
                    .position(|item| item.name().starts_with("CachePage-"))
                    .unwrap();
                assert!(
                    view.shared
                        .visible_message_item(first, generation)
                        .is_some()
                );
                let hidden = source
                    .iter()
                    .position(|item| item.name() == "Older-only.docx")
                    .unwrap();
                assert!(
                    view.shared
                        .visible_message_item(hidden, generation)
                        .is_none()
                );
                cx.notify();
                (generation, first)
            })
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                let mut next = view.shared.message_items().to_vec();
                let mut item = next[anchor.1].clone();
                item.message_id = "new-synthetic-attachment".into();
                item.created_at += chrono::Duration::hours(1);
                next.insert(0, item);
                view.shared.set_cache_window(super::SharedCacheWindow {
                    items: next,
                    scanned_messages: view.shared.message_cache.scanned + 1,
                    has_more_cached: false,
                    scan_limit: view.shared.message_cache.limit,
                });
                assert!(
                    view.shared
                        .visible_message_item(anchor.1, anchor.0)
                        .is_none()
                );
                cx.notify();
            });
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            let view = view.read(cx);
            let scroll = view.shared.message_list.scroll();
            assert_eq!(
                scroll.logical_scroll_top().item_ix,
                51,
                "incoming row keeps the old visible anchor"
            );
        });
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                // Invalidate the expanded cache and prove a search with no
                // initially matching rows can load without a scroll gesture.
                let app = view.app.clone();
                app.update(cx, |state, cx| state.set_shown(false, cx));
                view.cancel_bulk_delete_if_session_changed(cx);
                assert!(!view.initial_message_cache_current(cx));
                app.update(cx, |state, cx| state.set_shown(true, cx));
                view.refresh_shared_after_visibility_change(cx);
                assert_eq!(view.shared.message_cache.limit, INITIAL_SHARED_CACHE_LIMIT);
                view.run_shared(SharedCommand::Scope(SharedScope::Messages), window, cx);
                view.shared.set_query("Older-only".into());
                assert!(
                    !view
                        .shared
                        .message_items()
                        .iter()
                        .any(|item| item.name() == "Older-only.docx")
                );
                cx.notify();
            });
        });
        draw(&mut visual);
        draw(&mut visual);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(
                    view.shared.message_cache.limit,
                    INITIAL_SHARED_CACHE_LIMIT + SHARED_CACHE_STEP
                );
                let old = view
                    .shared
                    .message_items()
                    .iter()
                    .position(|item| item.name() == "Older-only.docx")
                    .unwrap();
                assert!(
                    view.shared
                        .visible_message_item(old, view.shared.message_generation)
                        .is_some()
                );
                let generation = view.shared.message_generation;
                view.shared.message_cache.more = true;
                view.shared.message_cache.failed = true;
                view.shared.message_cache.failed_limit = Some(view.shared.message_cache.limit);
                view.run_shared(SharedCommand::ExpandMessageCache(generation), window, cx);
                assert!(view.shared.message_cache.pending.is_none());
                cx.notify();
            });
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.shared.message_cache.failed);
            assert!(
                view.shared.message_cache.pending.is_none(),
                "failed reads do not retry from the tail"
            );
        });
        let retry = visual
            .debug_bounds("shared-messages-retry")
            .expect("failed-read retry");
        visual.simulate_click(retry.center(), Default::default());
        visual.run_until_parked();
        draw(&mut visual);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(!view.shared.message_cache.failed);
                assert!(view.shared.message_cache.pending.is_none());
                let limit = view.shared.message_cache.limit;
                let initial_generation = view.shared.initial_generation;
                view.shared.message_cache.more = true;
                view.read_expanded_shared_cache(limit + SHARED_CACHE_STEP, cx);
                let marker = view.shared.message_cache.pending.clone().unwrap();
                view.run_shared(
                    SharedCommand::ExpandMessageCache(view.shared.message_generation),
                    window,
                    cx,
                );
                assert!(Arc::ptr_eq(
                    view.shared.message_cache.pending.as_ref().unwrap(),
                    &marker
                ));
                view.set_covered(true, cx);
                assert!(view.shared.message_cache.pending.is_none());
                assert!(view.shared.initial_item(0, initial_generation).is_none());
                view.set_covered(false, cx);
                view.select_pane(ChannelPane::Posts, cx);
            });
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.shared.message_cache.limit,
                INITIAL_SHARED_CACHE_LIMIT + SHARED_CACHE_STEP
            );
        });
    }

    #[gpui_kit::test]
    fn shared_cache_refresh_keeps_failed_extension_retry(cx: &mut gpui_kit::TestAppContext) {
        use super::{
            ChannelPane, ConversationView, INITIAL_SHARED_CACHE_LIMIT, SHARED_CACHE_STEP,
            SharedScope,
        };
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};
        use std::sync::Arc;
        use store::{MessageRecord, Store};
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store.clone(),
                    Mode {
                        demo: true,
                        read_only: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (index, limit) in [
            INITIAL_SHARED_CACHE_LIMIT,
            INITIAL_SHARED_CACHE_LIMIT + SHARED_CACHE_STEP,
        ]
        .into_iter()
        .enumerate()
        {
            let failed = limit + SHARED_CACHE_STEP;
            let name = format!("fresh-during-failed-extension-{index}.docx");
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.select_pane(ChannelPane::Shared, cx);
                    view.run_shared(SharedCommand::Scope(SharedScope::Messages), window, cx);
                    assert_eq!(view.shared.message_cache.limit, limit);
                    view.shared.message_cache.failed = true;
                    view.shared.message_cache.failed_limit = Some(failed);
                    view.shared.message_cache.more = true;
                    store.upsert_messages(&[MessageRecord {
                        conversation_id: "demo-channel-1-1".into(),
                        message_id: format!("refresh-after-expansion-failure-{index}"),
                        reply_to_id: None, sender_id: None, sender_name: Some("Synthetic".into()),
                        created_at: chrono::Utc::now() + chrono::Duration::days(1),
                        edited_at: None, deleted: false, body_html: "<p>Message</p>".into(),
                        attachments_json: format!(r#"[{{"content_type":"reference","name":"{name}","url":"https://x/{name}","text":null,"size":10}}]"#),
                        reactions_json: "[]".into(), mentions_json: "[]".into(), sender_application_id: None,
                        links_json: "[]".into(), subject: None, call_event_json: None,
                        importance: Default::default(), shared_in_main: false,
                    }]).unwrap();
                    view.refresh_shared_items(cx);
                    let cache = &view.shared.message_cache;
                    assert_eq!(cache.rereading, cache.pending.is_some());
                    assert!(!cache.loading_more(), "the same window is only read again");
                });
            });
            visual.run_until_parked();
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    assert_eq!(view.shared.message_cache.limit, limit);
                    assert!(
                        view.shared
                            .message_items()
                            .iter()
                            .any(|item| item.name() == name)
                    );
                    assert_eq!(view.shared.message_cache.failed_limit, Some(failed));
                    assert!(view.shared.message_cache.failed);
                    assert!(!view.shared.message_cache.expandable());
                    assert!(view.shared.message_cache.pending.is_none());
                    view.run_shared(
                        SharedCommand::RetryMessageCache(view.shared.message_generation),
                        window,
                        cx,
                    );
                });
            });
            visual.run_until_parked();
            visual.update(|_, cx| {
                let view = view.read(cx);
                assert_eq!(view.shared.message_cache.limit, failed);
                assert!(!view.shared.message_cache.failed);
                assert!(view.shared.message_cache.failed_limit.is_none());
            });
        }
    }

    #[test]
    fn older_history_can_load_again_after_each_answer() {
        let mut history = super::MessageCache::default();
        history.server_history_loading = Some(std::sync::Arc::new(()));
        assert!(!history.wants_server_history());
        history.take_server_history(None);
        assert!(history.server_history_failed && history.wants_server_history());
        history.take_server_history(Some((3, true)));
        assert_eq!(
            history.limit,
            super::INITIAL_SHARED_CACHE_LIMIT + super::SHARED_CACHE_STEP
        );
        assert!(history.wants_server_history());
        history.take_server_history(Some((0, true)));
        assert!(history.wants_server_history());
        history.take_server_history(Some((0, false)));
        assert!(!history.wants_server_history());
        history = super::MessageCache {
            limit: super::MAX_SHARED_CACHE_LIMIT,
            ..Default::default()
        };
        assert!(!history.wants_server_history());
    }

    #[test]
    fn shared_cache_auto_expansion_stops_at_failure_pending_or_limit() {
        use std::sync::Arc;
        let mut cache = super::MessageCache {
            more: true,
            ..Default::default()
        };
        assert!(cache.expandable());
        cache.failed = true;
        assert!(!cache.expandable());
        cache.failed = false;
        cache.pending = Some(Arc::new(()));
        assert!(!cache.expandable());
        assert!(cache.loading_more());
        cache.rereading = true;
        assert!(!cache.expandable() && !cache.loading_more() && cache.can_grow());
        assert!(!cache.dirty);
        cache.drop_reread();
        assert!(cache.expandable() && !cache.rereading);
        assert!(cache.dirty, "the dropped read is made up for later");
        cache.limit = super::MAX_SHARED_CACHE_LIMIT;
        assert!(!cache.expandable());
    }

    #[gpui_kit::test]
    fn access_overview_demo_read_only_closes_and_clears_on_org_switch(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{AccessPanelState, AccessTab, ChannelPane, ConversationView};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, WindowOptions};
        use std::sync::Arc;
        use store::Store;
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        read_only: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let Listing::Ready(entries) = &view.shared.listing else {
                    panic!("demo listing not ready")
                };
                let index = entries.iter().position(|e| !e.is_folder()).unwrap();
                let folder_index = entries.iter().position(DriveEntry::is_folder).unwrap();
                let parent = view.shared.path.as_ref().unwrap().current().clone();
                let generation = view.shared.generation;
                view.run_shared(SharedCommand::AccessOverview(index, generation), window, cx);
                let panel = view.shared.access_overview.as_ref().unwrap();
                let AccessPanelState::Ready(overview) = &panel.state else {
                    panic!("demo overview not ready")
                };
                assert_eq!(overview.permissions.len(), 4);
                assert_eq!(
                    overview.permissions[0].principals[0]
                        .display_name
                        .as_deref(),
                    Some("Alex Demo")
                );
                assert!(view.access_panel_current(panel, cx));
                assert_eq!(panel.tab, AccessTab::People);
                let search = panel.search.clone();
                view.run_shared(SharedCommand::AccessTab(AccessTab::Groups), window, cx);
                assert_eq!(
                    view.shared.access_overview.as_ref().unwrap().tab,
                    AccessTab::Groups
                );
                search.update(cx, |input, cx| input.set_value("Project", window, cx));
                assert_eq!(search.read(cx).value().to_string(), "Project");
                view.run_shared(SharedCommand::AccessTab(AccessTab::Links), window, cx);
                assert_eq!(
                    view.shared.access_overview.as_ref().unwrap().tab,
                    AccessTab::Links
                );
                assert!(view.access_overview_active(cx));
                // Demo cannot open the original browser route.
                view.run_shared(SharedCommand::OpenAccessInSharePoint, window, cx);
                assert!(view.access_overview_active(cx));
                // In a writable view the read-only overview still blocks
                // new drops, without cancelling existing upload work.
                view.app.update(cx, |state, _| state.mode.read_only = false);
                view.shared.uploads_running = 1;
                view.upload_paths(
                    vec![std::path::PathBuf::from("synthetic-blocked-drop")],
                    window,
                    cx,
                );
                assert_eq!(view.shared.uploads_running, 1);
                assert!(view.access_overview_active(cx));
                assert_eq!(
                    view.app
                        .read(cx)
                        .notice
                        .as_ref()
                        .map(|notice| notice.text.as_str()),
                    Some(crate::i18n::tr("shared_tab.access_upload_blocked").as_str()),
                );
                view.shared.uploads_running = 0;
                view.app.update(cx, |state, _| state.mode.read_only = true);
                // A stale row command behind the visible panel is ignored.
                view.run_shared(SharedCommand::Open(folder_index, generation), window, cx);
                assert_eq!(view.shared.path.as_ref().unwrap().current(), &parent);
                assert!(view.shared.access_overview.is_some());
                // Simulate cancellation/epoch invalidation without a separate
                // AppState notification. A new visible row command must work.
                let previous = view
                    .shared
                    .access_overview
                    .as_ref()
                    .unwrap()
                    .cancelled
                    .clone();
                previous.store(true, Ordering::Release);
                assert!(!view.access_overview_active(cx));
                // Once the stored panel is stale, it no longer hides
                // the library or prevents a new file drop.
                view.app.update(cx, |state, _| state.mode.read_only = false);
                let missing = tempfile::tempdir().unwrap().path().join("not-present");
                view.upload_paths(vec![missing], window, cx);
                assert_eq!(view.shared.uploads_running, 1);
                view.app.update(cx, |state, _| state.mode.read_only = true);
                view.run_shared(SharedCommand::AccessOverview(index, generation), window, cx);
                let current = view.shared.access_overview.as_ref().unwrap();
                assert!(!Arc::ptr_eq(&previous, &current.cancelled));
                assert!(view.access_panel_current(current, cx));
                let current_flag = current.cancelled.clone();
                // A retained callback from a closed panel cannot affect a new
                // panel, even if it reopened on the same row and generation.
                view.run_access_panel(
                    &previous,
                    SharedCommand::AccessTab(AccessTab::Links),
                    window,
                    cx,
                );
                view.run_access_panel(&previous, SharedCommand::OpenAccessInSharePoint, window, cx);
                view.run_access_panel(&previous, SharedCommand::CloseAccessOverview, window, cx);
                assert_eq!(
                    view.shared.access_overview.as_ref().unwrap().tab,
                    AccessTab::People
                );
                view.run_access_panel(
                    &current_flag,
                    SharedCommand::AccessTab(AccessTab::Groups),
                    window,
                    cx,
                );
                assert_eq!(
                    view.shared.access_overview.as_ref().unwrap().tab,
                    AccessTab::Groups
                );
                view.run_access_panel(
                    &current_flag,
                    SharedCommand::CloseAccessOverview,
                    window,
                    cx,
                );
                assert!(view.shared.access_overview.is_none());
                view.run_shared(SharedCommand::AccessOverview(index, generation), window, cx);
                let flag = view
                    .shared
                    .access_overview
                    .as_ref()
                    .unwrap()
                    .cancelled
                    .clone();
                let app = view.app.clone();
                app.update(cx, |state, cx| state.set_shown(false, cx));
                assert!(flag.load(Ordering::Acquire));
                view.cancel_bulk_delete_if_session_changed(cx);
                assert!(view.shared.access_overview.is_none());
                app.update(cx, |state, cx| state.set_shown(true, cx));
                assert!(view.shared.access_overview.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_mixed_selection_downloads_as_one_zip_without_another_question(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{ChannelPane, ConversationView, Listing, SharedCommand};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, WindowOptions};
        use std::sync::{Arc, atomic::Ordering};
        use store::Store;
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        app_base::downloads::save_ask_where(&store, true);
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                assert!(view.selected_archive_available(cx));
                let Listing::Ready(entries) = &view.shared.listing else {
                    panic!("demo library")
                };
                let folder = entries
                    .iter()
                    .position(|entry| entry.name == "Specs")
                    .unwrap();
                let file = entries
                    .iter()
                    .position(|entry| entry.name == "Postmortem-Draft.docx")
                    .unwrap();
                let generation = view.shared.generation;
                view.run_shared(
                    SharedCommand::SelectFile(folder, true, generation),
                    window,
                    cx,
                );
                assert_eq!(view.shared.selected.len(), 1);
                assert!(
                    view.shared
                        .selected_archive_entries(generation, true)
                        .is_none()
                );
                view.run_shared(SharedCommand::SelectAllFiles(true, generation), window, cx);
                assert!(view.shared.selected.contains(&folder));
                assert_eq!(view.shared.selected.len(), 7);
                assert!(view.shared.selected_files(generation).is_none());
                assert!(view.shared.selected_mutable_files(generation).is_none());
                assert!(view.shared.selected_mutable_entries(generation).is_none());
                assert!(view.shared.selected_copyable_entries(generation).is_none());
                assert!(view.shared.selected_links().is_none());
                view.run_shared(SharedCommand::SelectAllFiles(false, generation), window, cx);
                assert_eq!(view.shared.selected.len(), 1);
                assert!(view.shared.selected.contains(&folder));
                view.run_shared(SharedCommand::ClearSelection(generation), window, cx);
                assert!(view.shared.selected.is_empty());
                view.run_shared(
                    SharedCommand::SelectFile(folder, true, generation),
                    window,
                    cx,
                );
                view.run_shared(
                    SharedCommand::SelectFile(file, true, generation),
                    window,
                    cx,
                );
                let stripped = view
                    .shared
                    .selected_archive_entries(generation, false)
                    .unwrap();
                assert!(stripped.iter().all(|(_, entry)| entry.web_url.is_empty()
                    && entry.download_url.is_none()
                    && entry.modified_by.is_none()));
                view.run_shared(
                    SharedCommand::DownloadSelectedArchive(generation),
                    window,
                    cx,
                );
                let pending = view.shared.pending_folder_archive.as_ref().unwrap();
                let flag = pending.flag.clone();
                assert!(view.selected_archive_active(cx));
                assert!(view.library_mutation_allowed(cx));
                view.run_shared(
                    SharedCommand::SelectFile(file, false, generation),
                    window,
                    cx,
                );
                assert!(flag.load(Ordering::Acquire));
                assert!(view.shared.pending_folder_archive.is_none());
                view.shared.select_entry(file, true, true);
                view.run_shared(
                    SharedCommand::DownloadSelectedArchive(generation),
                    window,
                    cx,
                );
                let pending = view.shared.pending_folder_archive.as_ref().unwrap();
                let flag = pending.flag.clone();
                let app = view.app.clone();
                app.update(cx, |state, cx| state.set_shown(false, cx));
                assert!(flag.load(Ordering::Acquire));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn folder_archive_context_rejects_refresh_cover_and_org_reentry(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{ChannelPane, ConversationView, FolderArchiveContext, PendingFolderArchive};
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, WindowOptions};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use store::Store;
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                let capture = |view: &ConversationView, cx: &gpui_kit::App| {
                    let Listing::Ready(entries) = &view.shared.listing else {
                        panic!("demo listing not ready")
                    };
                    let (index, entry) = entries
                        .iter()
                        .enumerate()
                        .find(|(_, e)| e.is_folder())
                        .unwrap();
                    FolderArchiveContext {
                        conversation: view.conversation_id().unwrap(),
                        folder: view.shared.path.as_ref().unwrap().current().clone(),
                        entry: entry.clone(),
                        index,
                        generation: view.shared.generation,
                        org_epoch: view.app.read(cx).org_visibility_epoch(),
                        demo: true,
                        engine: None,
                    }
                };
                let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
                let original = capture(view, cx);
                assert!(view.folder_archive_context_matches(&original, cx));
                let flag = Arc::new(AtomicBool::new(false));
                view.shared.pending_folder_archive = Some(PendingFolderArchive {
                    flag: flag.clone(),
                    permit: Some(semaphore.clone().try_acquire_owned().unwrap()),
                    preparation: None,
                    selected: None,
                });
                view.load_library(cx);
                assert!(!view.folder_archive_context_matches(&original, cx));
                assert!(flag.load(Ordering::Acquire));
                let pre_cover = capture(view, cx);
                let flag = Arc::new(AtomicBool::new(false));
                view.shared.pending_folder_archive = Some(PendingFolderArchive {
                    flag: flag.clone(),
                    permit: Some(semaphore.clone().try_acquire_owned().unwrap()),
                    preparation: None,
                    selected: None,
                });
                view.set_covered(true, cx);
                assert!(!view.folder_archive_context_matches(&pre_cover, cx));
                assert!(flag.load(Ordering::Acquire));
                assert!(semaphore.clone().try_acquire_owned().is_ok());
                view.set_covered(false, cx);
                let pre_switch = capture(view, cx);
                let cancel = Arc::new(AtomicBool::new(false));
                let app = view.app.clone();
                assert!(app.update(cx, |state, _| {
                    state.register_org_leave_cancellation(pre_switch.org_epoch, &cancel)
                }));
                app.update(cx, |state, cx| state.set_shown(false, cx));
                assert!(cancel.load(Ordering::Acquire));
                app.update(cx, |state, cx| state.set_shown(true, cx));
                assert!(!view.folder_archive_context_matches(&pre_switch, cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn shared_filter_escape_preserves_an_unrelated_folder_edit(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, EntityInputHandler as _, WindowOptions};
        use std::sync::Arc;
        use store::Store;

        use super::{ChannelPane, ConversationView};
        use crate::app_state::{AppState, Mode, Selection};

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel("demo-channel-1-1".into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.select_pane(ChannelPane::Shared, cx);
                assert!(view.shared_active());
                view.toggle_shared_search(window, cx);
                let search = view.shared.search.as_ref().unwrap().0.clone();
                search.update(cx, |input, cx| input.set_value("Roadmap", window, cx));
                view.shared.set_query("Roadmap".into());
                view.toggle_new_folder(window, cx);
                assert!(view.shared.new_folder_open);
                view.new_folder_input
                    .as_ref()
                    .unwrap()
                    .update(cx, |input, cx| {
                        input.set_value("Unsubmitted draft", window, cx);
                    });
                search.update(cx, |input, cx| input.focus(window, cx));
            });
            window.render_frame(cx);
            let input = view.read(cx).shared.search.as_ref().unwrap().0.clone();
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "ka", None, window, cx);
            });
            assert!(view.read(cx).shared_search_has_focus(window, cx));
            assert!(input.update(cx, |input, cx| {
                input.marked_text_range(window, cx).is_some()
            }));
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(view.read(cx).shared.new_folder_open);
            assert!(view.read(cx).shared.search.is_some());
            view.update(cx, |view, cx| {
                // An upload that ends meanwhile reads the folder again.
                let folder = view.shared.path.as_ref().unwrap().current().clone();
                view.finish_change(&folder, Ok(()), "", cx);
                assert!(view.shared.new_folder_open);
            });
            input.update(cx, |input, cx| input.unmark_text(window, cx));
            window.press("escape", cx);
            window.render_frame(cx);
            {
                let read = view.read(cx);
                assert!(read.shared.search.is_none());
                assert!(read.shared.query.is_empty());
                assert!(read.shared.new_folder_open);
            }
            // Manage access owns Escape while displayed, including marked
            // input. The underlying unsubmitted New folder draft survives.
            let access_search = view.update(cx, |view, cx| {
                let Listing::Ready(listed) = &view.shared.listing else {
                    panic!("listing")
                };
                let index = listed.iter().position(|entry| !entry.is_folder()).unwrap();
                view.open_access_overview(index, view.shared.generation, window, cx);
                let input = view.shared.access_overview.as_ref().unwrap().search.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
                input
            });
            window.render_frame(cx);
            access_search.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "ka", None, window, cx);
            });
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(view.read(cx).shared.access_overview.is_some());
            assert!(view.read(cx).shared.new_folder_open);
            access_search.update(cx, |input, cx| input.unmark_text(window, cx));
            window.press("escape", cx);
            window.render_frame(cx);
            let view = view.read(cx);
            assert!(view.shared.access_overview.is_none());
            assert!(view.shared.search.is_none());
            assert!(view.shared.query.is_empty());
            assert!(view.shared.new_folder_open);
            assert_eq!(
                view.new_folder_input
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .value()
                    .as_ref(),
                "Unsubmitted draft"
            );
            assert!(view.focus_handle.is_focused(window));
        })
        .unwrap();
    }

    #[test]
    fn library_mutation_rejects_old_menus_and_clears_confirmation_on_navigation() {
        let mut state = library();
        let entry = match &state.listing {
            Listing::Ready(entries) => entries[0].clone(),
            _ => unreachable!(),
        };
        state.path = Some(super::LibraryPath::new(super::Crumb {
            name: "General".into(),
            folder: super::DriveFolder {
                drive_id: entry.drive_id.clone(),
                item_id: entry.parent_item_id.clone().unwrap(),
            },
            web_url: "https://demo.sharepoint.example".into(),
        }));
        assert_eq!(state.mutable_entry(0, 0), Some(entry.clone()));
        state.generation += 1;
        assert!(state.mutable_entry(0, 0).is_none());
        state.rename_entry = Some(entry);
        state.new_folder_open = true;
        state.clear_edit();
        assert!(state.rename_entry.is_none());
        assert!(!state.new_folder_open);
        state.mutation_running = Some(state.generation);
        assert!(state.mutable_entry(0, state.generation).is_none());
        state.mutation_running = None;
        state.uploads_running = 1;
        assert!(state.mutable_entry(0, state.generation).is_none());
        state.uploads_running = 0;
        state.creations_running = 1;
        assert!(state.mutable_entry(0, state.generation).is_none());
    }

    #[test]
    fn a_renamed_file_keeps_its_extension() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let mut entry = demo
            .children(&root.id)
            .into_iter()
            .find(|entry| !entry.is_folder())
            .unwrap();
        for (name, stem, extension) in [
            ("Plan.v2.docx", "Plan.v2", ".docx"),
            ("README", "README", ""),
            (".gitignore", ".gitignore", ""),
        ] {
            entry.name = name.into();
            assert_eq!(super::split_extension(&entry), (stem, extension));
        }
        entry.name = "Release 1.2".into();
        entry.child_count = Some(0);
        assert_eq!(super::split_extension(&entry), ("Release 1.2", ""));
    }

    #[test]
    fn library_mutation_reports_interrupted_write_as_unconfirmed() {
        let interrupted = teams_core::Error::Graph(graph::Error::Session(
            session::Error::WriteInterrupted("lost connection".into()),
        ));
        assert_eq!(
            super::library_mutation_error_key(&interrupted),
            "shared_tab.change_unconfirmed"
        );
        for (status, key) in [
            (0, "shared_tab.change_unconfirmed"),
            (408, "shared_tab.change_unconfirmed"),
            (503, "shared_tab.change_unconfirmed"),
            (403, "shared_tab.permission_denied"),
            (412, "shared_tab.item_changed"),
            (409, "shared_tab.name_conflict"),
        ] {
            let error = teams_core::Error::Graph(graph::Error::Session(session::Error::api(
                status,
                "https://graph.microsoft.com/mock",
                serde_json::json!({}),
            )));
            assert_eq!(super::library_mutation_error_key(&error), key);
        }
        let changed = teams_core::Error::Graph(graph::Error::LibraryItemChanged);
        assert_eq!(
            super::library_mutation_error_key(&changed),
            "shared_tab.item_changed"
        );
    }

    #[test]
    fn mutation_completion_refreshes_unresolved_root_and_respects_operation_owner() {
        let mut state = library();
        let parent = super::DriveFolder {
            drive_id: "drive".into(),
            item_id: "root".into(),
        };
        state.listing = Listing::Loading;
        state.mutation_running = Some(2);
        assert!(!state.finish_mutation(1, &parent, None));
        assert_eq!(state.mutation_running, Some(2));
        assert!(state.finish_mutation(2, &parent, None));
        assert!(state.mutation_running.is_none());
        assert!(!state.finish_mutation(2, &parent, None));
    }

    #[test]
    fn library_mutation_completion_preserves_a_messages_filter() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let folder = demo
            .children(&root.id)
            .into_iter()
            .find(DriveEntry::is_folder)
            .unwrap();
        for (scope, expected_query) in [
            (super::SharedScope::Library, ""),
            (super::SharedScope::Messages, "Roadmap"),
        ] {
            let mut state = library();
            let mut path = super::LibraryPath::new(super::Crumb {
                name: root.name.clone(),
                folder: root.folder(),
                web_url: root.web_url.clone(),
            });
            path.enter(&folder);
            state.path = Some(path);
            state.scope = scope;
            state.set_query("Roadmap".into());
            state.mutation_running = Some(2);
            assert!(state.finish_mutation(2, &root.folder(), Some(&folder.folder())));
            assert_eq!(state.path.as_ref().unwrap().current(), &root.folder());
            assert_eq!(state.query, expected_query);
            assert!(state.mutation_running.is_none());
        }
    }

    #[test]
    fn library_change_exits_a_changed_subtree_without_affecting_unrelated_folders() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let folder = demo
            .children(&root.id)
            .into_iter()
            .find(DriveEntry::is_folder)
            .unwrap();
        let nested = demo.create_folder(&folder.id, "Nested");
        let mut state = library();
        let mut path = super::LibraryPath::new(super::Crumb {
            name: root.name.clone(),
            folder: root.folder(),
            web_url: root.web_url.clone(),
        });
        path.enter(&folder);
        path.enter(&nested);
        state.path = Some(path);
        assert!(state.return_from_changed_folder(&folder.folder()));
        assert_eq!(state.path.as_ref().unwrap().current(), &root.folder());
        assert!(!state.return_from_changed_folder(&folder.folder()));
    }

    #[test]
    fn bulk_selection_requires_exact_current_file_identities_and_generation() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let mut state = library();
        state.path = Some(super::LibraryPath::new(super::Crumb {
            name: root.name.clone(),
            folder: root.folder(),
            web_url: root.web_url.clone(),
        }));
        state.select_all_files(true);
        let generation = state.generation;
        let selected = state.selected_files(generation).unwrap();
        assert!(selected.len() > 1);
        assert!(
            selected.iter().all(|entry| !entry.is_folder()
                && entry.parent_item_id.as_deref() == Some(root.id.as_str()))
        );
        state.set_sort(super::LibrarySort {
            descending: true,
            ..Default::default()
        });
        assert!(state.selected_files(generation).is_none());
        let reordered = state.selected_files(state.generation).unwrap();
        let ids = |files: &[DriveEntry]| {
            files
                .iter()
                .map(|entry| entry.id.clone())
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(ids(&selected), ids(&reordered));
        state.set_query("not-in-demo".into());
        assert!(state.selected_files(state.generation).is_none());
    }

    #[test]
    fn bulk_selection_refuses_folder_and_cross_drive_or_duplicate_identity() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let mut state = library();
        state.path = Some(super::LibraryPath::new(super::Crumb {
            name: root.name.clone(),
            folder: root.folder(),
            web_url: root.web_url.clone(),
        }));
        let Listing::Ready(entries) = &mut state.listing else {
            unreachable!()
        };
        let folder = entries.iter().position(DriveEntry::is_folder).unwrap();
        state.selected.insert(folder);
        assert!(state.selected_files(state.generation).is_none());
        state.selected.clear();
        let Listing::Ready(entries) = &mut state.listing else {
            unreachable!()
        };
        let first = entries.iter().position(|entry| !entry.is_folder()).unwrap();
        entries[first].drive_id = "different-drive".into();
        state.selected.insert(first);
        assert!(state.selected_files(state.generation).is_none());
        let Listing::Ready(entries) = &mut state.listing else {
            unreachable!()
        };
        entries[first].drive_id = root.drive_id.clone();
        let duplicate = entries[first].clone();
        entries.push(duplicate);
        state.selected.insert(entries.len() - 1);
        assert!(state.selected_files(state.generation).is_none());
    }

    #[test]
    fn library_read_actions_cannot_target_a_new_listing_using_a_stale_row_index() {
        let mut state = library();
        let initial_generation = state.generation;
        assert!(state.listed_entry(0, initial_generation).is_some());
        state.generation += 1; // start refresh
        state.listing = Listing::Loading;
        assert!(state.listed_entry(0, initial_generation).is_none());
        state.listing = library().listing;
        assert!(state.listed_entry(0, initial_generation).is_none());
        assert!(state.listed_entry(0, state.generation).is_some());
        state.set_query("not-in-demo".into());
        assert!(state.listed_entry(0, state.generation).is_none());
    }

    #[test]
    fn library_filter_select_all_uses_only_visible_original_indices() {
        let mut state = library();
        let name = match &state.listing {
            Listing::Ready(entries) => entries
                .iter()
                .find(|entry| !entry.is_folder())
                .unwrap()
                .name
                .clone(),
            _ => unreachable!(),
        };
        state.select_all_files(true);
        assert!(state.selected.len() > 1);
        state.set_query(name.clone());
        assert!(state.selected.is_empty());
        state.select_all_files(true);
        assert_eq!(
            state.selected,
            state
                .visible_indices()
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(state.selected.len(), 1);
        let selected = state.selected.clone();
        let links = state.selected_links();
        state.set_sort(super::LibrarySort {
            descending: true,
            ..Default::default()
        });
        assert_eq!(state.selected, selected);
        assert_eq!(state.selected_links(), links);
        state.close_search();
        assert!(state.selected.is_empty());
    }

    #[test]
    fn select_all_skips_folders_and_clears_the_selection() {
        let mut state = library();
        let Listing::Ready(entries) = &state.listing else {
            unreachable!()
        };
        let folder = entries.iter().position(DriveEntry::is_folder).unwrap();
        let files = entries.iter().filter(|entry| !entry.is_folder()).count();
        state.select_file(folder, true);
        state.select_file(usize::MAX, true);
        assert!(state.selected.is_empty());
        state.select_all_files(true);
        assert_eq!(state.selected.len(), files);
        assert!(!state.selected.contains(&folder));
        state.select_all_files(false);
        assert_eq!(state.selected_links(), None);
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

    #[test]
    fn a_threads_channel_calls_its_first_tab_conversation() {
        assert_eq!(super::posts_label_of(ChannelKind::Posts), "Posts");
        assert_eq!(super::posts_label_of(ChannelKind::Threads), "Conversation");
    }

    #[test]
    fn build_internet_shortcut_validates_url_and_name() {
        let (name, bytes) =
            super::build_internet_shortcut("https://example.com/docs", "Project Docs").unwrap();
        assert_eq!(name, "Project Docs.url");
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "[InternetShortcut]\r\nURL=https://example.com/docs\r\n"
        );
        let (name2, _) = super::build_internet_shortcut("http://example.com", "Plan.URL").unwrap();
        assert_eq!(name2, "Plan.URL");
        assert!(super::build_internet_shortcut("javascript:alert(1)", "Bad").is_err());
        assert!(super::build_internet_shortcut("https://example.com\nURL=evil", "Bad").is_err());
        assert!(super::build_internet_shortcut("https://[", "Bad").is_err());
        assert!(super::build_internet_shortcut("https://example.com:abc", "Bad").is_err());
        assert!(super::build_internet_shortcut("https://example.com", "bad/name").is_err());
    }
}

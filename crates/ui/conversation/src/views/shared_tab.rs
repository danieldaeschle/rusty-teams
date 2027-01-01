use app_ui_kit::list_cursor::{ListMarks, RING_WIDTH, TabStop as _, with_mouse_press};
use app_ui_kit::spoken::{
    SpokenControl as _, announcement, counted, joined, read_heading, read_news, read_text,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use chrono::{FixedOffset, Local, NaiveDate, Offset as _};
use gpui_kit::assets::IconName;
use gpui_kit::base::Scrollbar;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Disableable as _, Side,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    AccessLinkScope, AccessLinkType, AccessOrigin, AccessPrincipalKind, AccessRole, DriveEntry,
    LibraryAccessOverview, PermissionChange,
};

use super::drive_entry::{BADGE_SIZE, entry_badge, modified_text};
use super::file_badge::file_badge;
use super::widgets::{icon, menu_icon};
use crate::office_files::OfficeFile;

use crate::channel_files::{
    LibraryPath, LibrarySort, LibrarySortField, MessageFilter, SharedContent, SharedGroup,
    SharedItem, grouped_items, size_label, visible_library_indices,
};
use crate::downloads::{DownloadState, MAX_BULK_DOWNLOAD_FILES, percent_label};
use crate::i18n::{tr, tr_with};
use crate::theme;

const SIDE_PADDING: f32 = 20.;
pub const ROW_HEIGHT: f32 = 40.;
/// Of rows that were not drawn yet. Less than the real height leaves a row that the keys jump to cut.
pub const MESSAGE_ROW_HEIGHT: f32 = 52.;
const MODIFIED_WIDTH: f32 = 110.;
const MODIFIED_BY_WIDTH: f32 = 160.;
const SIZE_WIDTH: f32 = 90.;
const SKELETON_ROWS: usize = 6;
const NEW_FOLDER_WIDTH: f32 = 220.;
pub const SHARED_CURSOR_TAG: &str = "shared-tab/cursor";
pub const CHAT_UPLOAD_TAG: &str = "shared-tab/upload-to-chat";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedScope {
    Library,
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageItemAction {
    Open,
    Download,
    CopyLink,
    AddTab,
    JumpToPost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccessTab {
    #[default]
    People,
    Groups,
    Links,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedCommand {
    Scope(SharedScope),
    Filter(MessageFilter),
    ExpandMessageCache(u64),
    RetryMessageCache(u64),
    LoadOlderHistory(u64),
    ToggleSearch,
    UploadToChat,
    Sort(LibrarySortField),
    SortDirection(bool),
    /// The folder, and whether the keyboard opened it.
    Crumb(usize, bool),
    Open(usize, u64),
    OpenInBrowser(usize, u64),
    Download(usize, u64),
    DownloadFolder(usize, u64),
    VersionHistory(usize, u64),
    AccessOverview(usize, u64),
    CloseAccessOverview,
    AccessTab(AccessTab),
    OpenAccessInSharePoint,
    AccessChange(usize, u64, PermissionChange),
    Share(usize, u64),
    CopyLink(usize, u64),
    Rename(usize, u64),
    FolderColor(usize, u64, u8),
    Move(usize, u64),
    Copy(usize, u64),
    Delete(usize, u64),
    SelectFile(usize, bool, u64),
    SelectAllFiles(bool, u64),
    ClearSelection(u64),
    DownloadSelectedArchive(u64),
    CopySelectedLinks(u64),
    DownloadSelected(u64),
    MoveSelected(u64),
    CopySelected(u64),
    DeleteSelected(u64),
    CancelBulkDelete(u64),
    Retry,
    ToggleNewFolder,
    NewDocument(OfficeFile),
    NewLink,
    UploadFiles,
    UploadFolder,
    OpenSharePoint,
    OpenItem(usize),
    JumpToPost(usize),
    MessageItem(usize, u64, MessageItemAction),
    RecapItem(usize, u64, MessageItemAction),
}

pub type SharedRun = Rc<dyn Fn(SharedCommand, &mut Window, &mut App)>;

pub enum Listing {
    Loading,
    Failed(String),
    Ready(Vec<DriveEntry>),
}

/// Where a row stands in the drawn list, and what it shows in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowPlace {
    pub row: usize,
    pub source: usize,
}

pub type KeyedRows = Rc<Vec<(SharedString, RowPlace)>>;

type GoToRow = dyn Fn(SharedString, &mut App);
type OnListEvent<E> = dyn Fn(&E, &mut Window, &mut App);

/// The keyboard in the files of this tab.
#[derive(Clone)]
pub struct RowKeys {
    pub marks: ListMarks,
    /// A press with the mouse moves the cursor too.
    pub go_to: Rc<GoToRow>,
    pub on_key: Rc<OnListEvent<KeyDownEvent>>,
    pub on_mouse_down: Rc<OnListEvent<MouseDownEvent>>,
}

/// What the keyboard does in one row.
#[derive(Debug, Clone, Copy, Default)]
pub struct RowFocus {
    pub has_keys: bool,
    /// Tab stops at the controls in the row.
    pub is_chosen: bool,
}

impl RowKeys {
    fn row(&self, key: &SharedString, draw: impl FnOnce(RowFocus) -> AnyElement) -> AnyElement {
        let drawn = draw(RowFocus {
            has_keys: self.marks.is_on(key),
            is_chosen: self.marks.is_chosen(key),
        });
        let (go_to, pressed) = (self.go_to.clone(), key.clone());
        let pressable = with_mouse_press(drawn, move |_, _, cx| go_to(pressed.clone(), cx));
        self.marks.mark(key, pressable).into_any_element()
    }

    fn hold(&self, body: AnyElement, name: String, has_rows: bool) -> Stateful<Div> {
        let on_key = self.on_key.clone();
        let on_mouse_down = self.on_mouse_down.clone();
        let list = v_flex().w_full().flex_1().min_h_0().child(body);
        self.marks
            .hold(list, ("shared-files", name), has_rows)
            .on_key_down(move |event, window, cx| on_key(event, window, cx))
            .on_any_mouse_down(move |event, window, cx| {
                // A button in the list leaves the keyboard where it is.
                if !window.default_prevented() {
                    on_mouse_down(event, window, cx);
                }
            })
    }
}

pub fn library_rows(entries: &[DriveEntry], query: &str, sort: LibrarySort) -> KeyedRows {
    let visible = visible_library_indices(entries, query, sort).into_iter();
    let rows = visible.enumerate().map(|(row, source)| {
        let place = RowPlace { row, source };
        (SharedString::from(entries[source].id.clone()), place)
    });
    Rc::new(rows.collect())
}

pub struct LibraryView<'a> {
    pub keys: RowKeys,
    pub rows: KeyedRows,
    pub scroll: &'a ScrollHandle,
    pub path: Option<&'a LibraryPath>,
    pub listing: &'a Listing,
    pub selected: &'a BTreeSet<usize>,
    pub can_download_selected: bool,
    pub selected_archive_available: bool,
    pub preparing_selected_archive: bool,
    pub can_download_selected_archive: bool,
    pub folder_archive_available: bool,
    pub can_move_selected: bool,
    pub can_copy_selected: bool,
    pub access_overview_available: bool,
    pub can_delete_selected: bool,
    pub bulk_delete_operation: Option<u64>,
    pub query: &'a str,
    pub sort: LibrarySort,
    pub search: Option<&'a Entity<InputState>>,
    pub new_folder: Option<&'a Entity<InputState>>,
    pub renaming: bool,
    pub writable: bool,
    pub can_write: bool,
    pub generation: u64,
    pub status: Option<&'a str>,
    pub download_states: Vec<Option<DownloadState>>,
}

/// The virtual list retains only a row map and the shared source snapshot.
/// Group and item rows keep exactly the same order as the original Shared UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageRow {
    Group(SharedGroup),
    Item(usize),
    More,
    Loading,
    Failed,
    LoadOlderServer,
}

struct MessageRows {
    source: Rc<Vec<SharedItem>>,
    rows: Vec<MessageRow>,
    keyed: KeyedRows,
    generation: u64,
    day: NaiveDate,
    offset: FixedOffset,
    end: Option<MessageRow>,
}

/// The id of the message and the address of the file, which also stay when an edit takes away
/// another file of the message. Only files with the same address are counted.
fn keyed_message_rows(rows: &[MessageRow], source: &[SharedItem]) -> KeyedRows {
    let mut copies = HashMap::<(&str, &str), usize>::new();
    let items = rows
        .iter()
        .enumerate()
        .filter_map(|(row, kind)| match kind {
            MessageRow::Item(source) => Some(RowPlace {
                row,
                source: *source,
            }),
            _ => None,
        });
    let keyed = items.map(|place| {
        let item = &source[place.source];
        let (message_id, address) = (item.message_id.as_str(), item.address());
        let nth = copies.entry((message_id, address)).or_default();
        *nth += 1;
        (format!("{message_id}/{nth}/{address}").into(), place)
    });
    Rc::new(keyed.collect())
}

impl MessageRows {
    fn anchor_in(&self, next: &Self, index: usize) -> Option<usize> {
        match *self.rows.get(index)? {
            MessageRow::Group(group) => next
                .rows
                .iter()
                .position(|row| *row == MessageRow::Group(group)),
            MessageRow::Item(source_index) => {
                let item = &self.source[source_index];
                // Author and parent-post labels can change while the same
                // attachment remains in the list (e.g. when an older root
                // enters the scan). They must not be part of the scroll anchor.
                let matches = |source: &[SharedItem], row: MessageRow| match row {
                    MessageRow::Item(i) => {
                        let candidate = &source[i];
                        candidate.message_id == item.message_id && candidate.content == item.content
                    }
                    _ => false,
                };
                // Preserve the occurrence of an identical attachment within
                // the same message rather than jumping to its first duplicate.
                let occurrence = self.rows[..index]
                    .iter()
                    .filter(|&&row| matches(&self.source, row))
                    .count();
                next.rows
                    .iter()
                    .enumerate()
                    .filter(|&(_, &row)| matches(&next.source, row))
                    .nth(occurrence)
                    .map(|(index, _)| index)
            }
            _ => None,
        }
    }
}

pub struct MessageList {
    scroll: ListState,
    /// Scrolls the rows while a screen reader is on, see `spoken_message_rows`.
    pub(super) spoken_scroll: ScrollHandle,
    snapshot: RefCell<Option<Rc<MessageRows>>>,
    hinted_width: Rc<Cell<Pixels>>,
}

impl Default for MessageList {
    fn default() -> Self {
        Self {
            scroll: ListState::new(0, ListAlignment::Top, px(300.)),
            spoken_scroll: ScrollHandle::new(),
            snapshot: RefCell::new(None),
            hinted_width: Rc::new(Cell::new(px(0.))),
        }
    }
}

impl MessageList {
    pub fn reset(&self) {
        self.snapshot.replace(None);
        self.scroll.reset(0);
        self.spoken_scroll.set_offset(Point::default());
        self.hinted_width.set(px(0.));
    }

    fn rows(&self, view: &MessagesView<'_>) -> Rc<MessageRows> {
        let now = Local::now();
        let day = now.date_naive();
        let offset = now.offset().fix();
        let end = if view.cache_failed || view.server_failed {
            Some(MessageRow::Failed)
        } else if view.cache_loading || view.server_loading {
            Some(MessageRow::Loading)
        } else if view.cache_can_expand {
            Some(MessageRow::More)
        } else if view.server_can_load_older {
            Some(MessageRow::LoadOlderServer)
        } else {
            None
        };
        let mut previous = self.snapshot.borrow_mut();
        if let Some(old) = previous.as_ref()
            && old.generation == view.generation
            && Rc::ptr_eq(&old.source, &view.items)
            && old.day == day
            && old.offset == offset
            && old.end == end
        {
            return old.clone();
        }
        let mut rows = Vec::new();
        for (group, indices) in grouped_items(&view.items, view.filter, view.query, day, offset) {
            rows.push(MessageRow::Group(group));
            rows.extend(indices.into_iter().map(MessageRow::Item));
        }
        rows.extend(end);
        let next = Rc::new(MessageRows {
            keyed: keyed_message_rows(&rows, &view.items),
            source: view.items.clone(),
            rows,
            generation: view.generation,
            day,
            offset,
            end,
        });
        if let Some(old) = previous.as_ref() {
            self.update_scroll(old, &next);
        } else {
            self.scroll
                .reset_with_uniform_height(next.rows.len(), px(MESSAGE_ROW_HEIGHT));
        }
        *previous = Some(next.clone());
        next
    }

    fn update_scroll(&self, old: &MessageRows, next: &MessageRows) {
        // Keep row height estimates across append and incoming messages. Only
        // fully equal rows can keep their existing measurements; metadata
        // changes still remeasure, and action generations still invalidate old
        // callbacks. Scroll anchors use the narrower identity in anchor_in.
        let same = |a: MessageRow, b: MessageRow| match (a, b) {
            (MessageRow::Item(a), MessageRow::Item(b)) => old.source[a] == next.source[b],
            _ => a == b,
        };
        let prefix = old
            .rows
            .iter()
            .zip(&next.rows)
            .take_while(|(a, b)| same(**a, **b))
            .count();
        let suffix = old.rows[prefix..]
            .iter()
            .rev()
            .zip(next.rows[prefix..].iter().rev())
            .take_while(|(a, b)| same(**a, **b))
            .count();
        let top = self.scroll.logical_scroll_top();
        if prefix == old.rows.len() && prefix == next.rows.len() {
            return;
        }
        self.scroll.splice(
            prefix..old.rows.len() - suffix,
            next.rows.len() - prefix - suffix,
        );
        // New rows have no height yet. Keep the scrollbar usable across
        // unmeasured items without measuring them eagerly.
        self.scroll
            .clone()
            .with_uniform_item_height(px(MESSAGE_ROW_HEIGHT));
        if top.item_ix == 0 && top.offset_in_item == px(0.) {
            self.scroll.scroll_to(ListOffset::default());
        } else if (prefix..old.rows.len() - suffix).contains(&top.item_ix) {
            // If a middle block changes on refresh, relocate the same anchor.
            // If it disappeared, ListState has already clamped to the splice.
            if let Some(index) = old.anchor_in(next, top.item_ix) {
                self.scroll.scroll_to(ListOffset {
                    item_ix: index,
                    ..top
                });
            }
        }
    }

    pub fn keyed_rows(&self) -> KeyedRows {
        let snapshot = self.snapshot.borrow();
        snapshot
            .as_ref()
            .map_or_else(Rc::default, |rows| rows.keyed.clone())
    }

    /// With the first file comes its heading, and with the last one the button after it.
    pub fn reveal(&self, place: RowPlace) {
        let snapshot = self.snapshot.borrow();
        let Some(rows) = snapshot.as_ref() else {
            return;
        };
        let is_end =
            |end: Option<&(SharedString, RowPlace)>| end.is_some_and(|(_, known)| *known == place);
        if is_end(rows.keyed.first()) {
            self.scroll.scroll_to(ListOffset::default());
        } else if is_end(rows.keyed.last()) {
            self.scroll.scroll_to_end();
        } else {
            self.scroll.scroll_to_reveal_item(place.row);
        }
    }

    pub(crate) fn scroll(&self) -> ListState {
        self.scroll.clone()
    }
}

pub struct MessagesView<'a> {
    pub keys: RowKeys,
    pub items: Rc<Vec<SharedItem>>,
    pub generation: u64,
    pub read_aloud: bool,
    pub filter: MessageFilter,
    pub query: &'a str,
    pub search: Option<&'a Entity<InputState>>,
    pub download: Rc<dyn Fn(&SharedItem, &App) -> Option<String>>,
    pub has_library: bool,
    /// Files can be sent to the chat from here.
    pub can_upload: bool,
    pub can_add_tab: bool,
    pub uploading: bool,
    pub list: &'a MessageList,
    pub cache_can_expand: bool,
    pub cache_loading: bool,
    pub cache_failed: bool,
    pub server_can_load_older: bool,
    pub server_loading: bool,
    pub server_failed: bool,
}

pub fn download_label(state: Option<&DownloadState>) -> Option<String> {
    match state? {
        DownloadState::Saving(percent) => Some(percent_label(*percent)),
        DownloadState::Saved(_) => Some(tr("shared_tab.saved")),
        DownloadState::Failed(_) => Some(tr("shared_tab.failed_retry")),
    }
}

fn segment(
    id: &'static str,
    label: String,
    active: bool,
    command: SharedCommand,
    run: &SharedRun,
) -> Stateful<Div> {
    let run = run.clone();
    div()
        .id(id)
        .px(px(12. - RING_WIDTH))
        .py(px(4. - RING_WIDTH))
        .tab_stop_that_takes_clicks()
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(theme::text_small())
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active {
            theme::text()
        } else {
            theme::text_muted()
        })
        .when(active, |segment| segment.bg(theme::border_strong()))
        .button_named(label.clone())
        .aria_toggled(active.into())
        .on_press(move |_, window, cx| run(command, window, cx))
        .child(label)
}

fn switch(scope: SharedScope, run: &SharedRun) -> Div {
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .child(segment(
            "shared-in-library",
            tr("shared_tab.in_library"),
            scope == SharedScope::Library,
            SharedCommand::Scope(SharedScope::Library),
            run,
        ))
        .child(segment(
            "shared-in-messages",
            tr("shared_tab.in_messages"),
            scope == SharedScope::Messages,
            SharedCommand::Scope(SharedScope::Messages),
            run,
        ))
}

fn new_button(run: &SharedRun) -> impl IntoElement {
    let run = run.clone();
    Button::new("library-new")
        .ghost()
        .compact()
        .icon(IconName::Plus)
        .label(tr("shared_tab.new_document"))
        .tab_stop(true)
        .dropdown_menu(move |popup, _, _| {
            let item = |label: &str, command| {
                let run = run.clone();
                PopupMenuItem::new(tr(label))
                    .on_click(move |_, window, cx| run(command, window, cx))
            };
            popup
                .item(item(
                    "shared_tab.upload_folder",
                    SharedCommand::ToggleNewFolder,
                ))
                .item(item(
                    "shared_tab.new_word",
                    SharedCommand::NewDocument(OfficeFile::Word),
                ))
                .item(item(
                    "shared_tab.new_excel",
                    SharedCommand::NewDocument(OfficeFile::Excel),
                ))
                .item(item(
                    "shared_tab.new_powerpoint",
                    SharedCommand::NewDocument(OfficeFile::PowerPoint),
                ))
                .item(item("shared_tab.new_link", SharedCommand::NewLink))
        })
}

fn upload_button(run: &SharedRun) -> impl IntoElement {
    let run = run.clone();
    Button::new("library-upload")
        .ghost()
        .compact()
        .icon(IconName::Upload)
        .label(tr("common.upload"))
        .tab_stop(true)
        .dropdown_menu(move |popup, _, _| {
            let item = |label, command| {
                let run = run.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| run(command, window, cx))
            };
            popup
                .item(item(
                    tr("shared_tab.filter_files"),
                    SharedCommand::UploadFiles,
                ))
                .item(item(
                    tr("shared_tab.upload_folder"),
                    SharedCommand::UploadFolder,
                ))
        })
}

fn tool_button(
    id: &'static str,
    label: String,
    glyph: IconName,
    command: SharedCommand,
    run: &SharedRun,
) -> impl IntoElement {
    let run = run.clone();
    Button::new(id)
        .ghost()
        .compact()
        .icon(glyph)
        .label(label)
        .on_click(move |_, window, cx| run(command, window, cx))
}

fn header(
    scope: SharedScope,
    has_library: bool,
    trailing: Option<AnyElement>,
    run: &SharedRun,
) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .py(px(8.))
        .gap(px(12.))
        .items_center()
        .when(has_library, |row| row.child(switch(scope, run)))
        .children(trailing)
}

fn crumb_trail(path: &LibraryPath, run: &SharedRun) -> Div {
    let last = path.crumbs().len() - 1;
    let mut trail = h_flex().flex_1().min_w_0().gap(px(4.)).items_center();
    for (index, crumb) in path.crumbs().iter().enumerate() {
        if index > 0 {
            trail = trail.child(icon(IconName::ChevronRight, 12., theme::text_faint()));
        }
        let run = run.clone();
        let current = index == last;
        trail = trail.child(
            div()
                .id(ElementId::NamedInteger(
                    "library-crumb".into(),
                    index as u64,
                ))
                .map(|folder| match current {
                    true => folder.px(px(4.)).py(px(2.)),
                    false => folder.px(px(4. - RING_WIDTH)).tab_stop_with_ring(),
                })
                .rounded(px(4.))
                .truncate()
                .text_size(theme::text_label())
                .font_weight(if current {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if current {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .when(current, |folder| folder.heading_reading(crumb.name.clone()))
                .when(!current, |folder| {
                    folder
                        .button_named(crumb.name.clone())
                        .cursor_pointer()
                        .hover(|folder| folder.bg(theme::row_hover()))
                        .on_press(move |press, window, cx| {
                            let by_keyboard = press.is_keyboard();
                            run(SharedCommand::Crumb(index, by_keyboard), window, cx)
                        })
                })
                .child(crumb.name.clone()),
        );
    }
    trail
}

fn column(width: Option<f32>) -> Div {
    match width {
        Some(width) => div().w(px(width)).flex_none().truncate(),
        None => div().flex_1().min_w_0().truncate(),
    }
}

/// A column title that sorts by its column, as in Teams. A second click turns the order around.
fn sort_title(field: LibrarySortField, sort: LibrarySort, run: &SharedRun) -> impl IntoElement {
    let run = run.clone();
    let active = sort.field == field;
    let arrow = if sort.descending {
        IconName::ArrowDown
    } else {
        IconName::ArrowUp
    };
    let order = active.then(|| direction_label(sort.descending));
    h_flex()
        .id(match field {
            LibrarySortField::Name => "library-column-name",
            LibrarySortField::Type => "library-column-type",
            LibrarySortField::Modified => "library-column-modified",
            LibrarySortField::ModifiedBy => "library-column-modified-by",
            LibrarySortField::Size => "library-column-size",
        })
        .min_w_0()
        .gap(px(4.))
        .items_center()
        .cursor_pointer()
        .hover(|title| title.text_color(theme::text()))
        .child(div().min_w_0().truncate().child(sort_label(field)))
        .children(active.then(|| icon(arrow, 12., theme::text_soft())))
        .button_named(joined([sort_label(field), order.unwrap_or_default()]))
        .on_press(move |_, window, cx| run(SharedCommand::Sort(field), window, cx))
}

fn column_header(
    files: usize,
    selected: usize,
    files_only_label: bool,
    generation: u64,
    sort: LibrarySort,
    run: &SharedRun,
) -> Div {
    let title = |field| sort_title(field, sort, run);
    let select_all = run.clone();
    h_flex()
        .w_full()
        .flex_none()
        .h(px(28.))
        .px(px(SIDE_PADDING))
        .gap(px(12.))
        .items_center()
        .text_size(theme::text_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_faint())
        .child(
            Checkbox::new("library-select-all")
                .accessibility_label(if files_only_label {
                    tr("shared_tab.selected_archive_select_all_files")
                } else {
                    tr("app_menu.select_all")
                })
                .checked(files > 0 && selected == files)
                .disabled(files == 0)
                .on_change(move |checked, window, cx| {
                    select_all(
                        SharedCommand::SelectAllFiles(*checked, generation),
                        window,
                        cx,
                    )
                }),
        )
        .child(
            column(None)
                .pl(px(BADGE_SIZE + 8.))
                .child(title(LibrarySortField::Name)),
        )
        .child(column(Some(MODIFIED_WIDTH)).child(title(LibrarySortField::Modified)))
        .child(column(Some(MODIFIED_BY_WIDTH)).child(title(LibrarySortField::ModifiedBy)))
        .child(column(Some(SIZE_WIDTH)).child(title(LibrarySortField::Size)))
}

#[allow(clippy::too_many_arguments)]
fn library_row_menu(
    popup: PopupMenu,
    folder: Option<Option<u8>>,
    folder_archive: bool,
    access_overview: bool,
    index: usize,
    generation: u64,
    mutation_generation: Option<u64>,
    run: &SharedRun,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let item = |label: String, glyph: IconName, command: SharedCommand| {
        let run = run.clone();
        PopupMenuItem::new(label)
            .icon(menu_icon(glyph))
            .on_click(move |_, window, cx| run(command, window, cx))
    };
    let popup = popup.item(item(
        tr("text_viewer.open_in_browser"),
        IconName::ExternalLink,
        SharedCommand::OpenInBrowser(index, generation),
    ));
    let popup = if folder.is_some() && folder_archive {
        popup.item(item(
            tr("shared_tab.folder_archive_download"),
            IconName::Download,
            SharedCommand::DownloadFolder(index, generation),
        ))
    } else if folder.is_some() {
        popup
    } else {
        popup
            .item(item(
                tr("text_viewer.download"),
                IconName::Download,
                SharedCommand::Download(index, generation),
            ))
            .item(item(
                tr("shared_tab.version_history"),
                IconName::Clock,
                SharedCommand::VersionHistory(index, generation),
            ))
    };
    let popup = popup.item(item(
        tr("common.copy_link"),
        IconName::Link,
        SharedCommand::CopyLink(index, generation),
    ));
    let popup = if folder.is_none() && access_overview {
        popup.item(item(
            tr("shared_tab.access_overview"),
            IconName::Users,
            SharedCommand::AccessOverview(index, generation),
        ))
    } else {
        popup
    };
    let popup = if let Some(generation) = mutation_generation {
        let popup = popup
            .item(item(
                tr("shared_tab.share"),
                IconName::Share,
                SharedCommand::Share(index, generation),
            ))
            .item(item(
                tr("shared_tab.copy_to"),
                IconName::Copy,
                SharedCommand::Copy(index, generation),
            ))
            .item(item(
                tr("shared_tab.move_to"),
                IconName::ArrowRight,
                SharedCommand::Move(index, generation),
            ))
            .item(item(
                tr("shared_tab.rename"),
                IconName::Pencil,
                SharedCommand::Rename(index, generation),
            ));
        let popup = match folder {
            Some(current) => {
                let run = run.clone();
                popup.submenu_with_icon(
                    Some(menu_icon(IconName::Palette)),
                    tr("shared_tab.folder_color"),
                    window,
                    cx,
                    move |submenu, _, _| {
                        folder_color_items(submenu, current, &run, move |color| {
                            SharedCommand::FolderColor(index, generation, color)
                        })
                    },
                )
            }
            None => popup,
        };
        popup.item(item(
            tr("common.delete"),
            IconName::Trash,
            SharedCommand::Delete(index, generation),
        ))
    } else {
        popup
    };
    popup
}

pub enum AccessOverviewView<'a> {
    Loading,
    Ready(&'a LibraryAccessOverview),
    Failed(&'a str),
}

fn access_role_key(role: AccessRole) -> &'static str {
    match role {
        AccessRole::Read => "shared_tab.access_view",
        AccessRole::Write => "shared_tab.access_edit",
        AccessRole::Owner => "team_page.owner",
        AccessRole::Unknown => "common.unknown",
    }
}

fn access_principal_key(kind: AccessPrincipalKind) -> &'static str {
    match kind {
        AccessPrincipalKind::Person => "search_page.person",
        AccessPrincipalKind::Group => "shared_tab.access_group",
        AccessPrincipalKind::Application => "shared_tab.access_application",
        AccessPrincipalKind::Unknown => "common.unknown",
    }
}

fn access_scope_key(scope: AccessLinkScope) -> &'static str {
    match scope {
        AccessLinkScope::Anyone => "shared_tab.access_anyone",
        AccessLinkScope::Organization => "shared_tab.access_org",
        AccessLinkScope::SpecificPeople => "shared_tab.access_specific",
        AccessLinkScope::ExistingAccess => "shared_tab.access_existing",
        AccessLinkScope::Unknown => "common.unknown",
    }
}
fn access_type_key(kind: AccessLinkType) -> &'static str {
    match kind {
        AccessLinkType::View => "shared_tab.access_view",
        AccessLinkType::Edit => "shared_tab.access_edit",
        AccessLinkType::Embed => "shared_tab.access_embed",
        AccessLinkType::Unknown => "common.unknown",
    }
}

// A display row is not a permission identity or a capability. In particular,
// a recipient named in a sharing link is not a direct People/Groups grant.
struct AccessDisplayRow {
    permission_index: usize,
    name: String,
    detail: String,
    roles: String,
    tab: Option<AccessTab>,
}

fn access_row_matches(row: &AccessDisplayRow, query: &str) -> bool {
    query.is_empty()
        || row.name.to_lowercase().contains(query)
        || row.detail.to_lowercase().contains(query)
}

fn access_display_rows(overview: &LibraryAccessOverview) -> Vec<AccessDisplayRow> {
    let mut rows = Vec::new();
    for (permission_index, permission) in overview.permissions.iter().enumerate() {
        let roles = permission
            .roles
            .iter()
            .map(|role| tr(access_role_key(*role)))
            .collect::<Vec<_>>()
            .join(", ");
        let origin = if permission.origin == AccessOrigin::Inherited {
            tr("shared_tab.access_inherited")
        } else {
            String::new()
        };
        if let Some(link) = permission.link {
            let mut details = permission
                .principals
                .iter()
                .map(|principal| {
                    format!(
                        "{} · {}",
                        principal
                            .display_name
                            .clone()
                            .unwrap_or_else(|| tr("common.unknown")),
                        tr(access_principal_key(principal.kind))
                    )
                })
                .collect::<Vec<_>>();
            if link.prevents_download == Some(true) {
                details.push(tr("shared_tab.access_no_download"));
            }
            if !origin.is_empty() {
                details.push(origin);
            }
            rows.push(AccessDisplayRow {
                permission_index,
                name: format!(
                    "{} · {}",
                    tr(access_scope_key(link.scope)),
                    tr(access_type_key(link.kind))
                ),
                detail: details.join(" · "),
                roles,
                tab: Some(AccessTab::Links),
            });
            continue;
        }
        for principal in &permission.principals {
            rows.push(AccessDisplayRow {
                permission_index,
                name: principal
                    .display_name
                    .clone()
                    .unwrap_or_else(|| tr("common.unknown")),
                detail: [tr(access_principal_key(principal.kind)), origin.clone()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · "),
                roles: roles.clone(),
                tab: match principal.kind {
                    AccessPrincipalKind::Person => Some(AccessTab::People),
                    AccessPrincipalKind::Group => Some(AccessTab::Groups),
                    AccessPrincipalKind::Application | AccessPrincipalKind::Unknown => None,
                },
            });
        }
        if permission.principals.is_empty() {
            rows.push(AccessDisplayRow {
                permission_index,
                name: tr("common.unknown"),
                detail: origin,
                roles,
                tab: None,
            });
        }
    }
    rows
}

pub(super) fn access_change_role(
    permission: &teams_core::AccessPermission,
    demo_mutable: bool,
) -> Option<AccessRole> {
    if permission.link.is_some()
        || permission.origin == AccessOrigin::Inherited
        || !matches!(permission.principals.as_slice(), [principal] if principal.kind == AccessPrincipalKind::Person
            && principal.display_name.as_ref().is_some_and(|name| !name.trim().is_empty()))
    {
        return None;
    }
    let role = match permission.roles.as_slice() {
        [AccessRole::Read] => AccessRole::Read,
        [AccessRole::Write] => AccessRole::Write,
        _ => return None,
    };
    (demo_mutable
        || permission
            .mutation
            .as_ref()
            .is_some_and(|proof| proof.role() == role))
    .then_some(role)
}

fn access_name_key(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.trim()
        .chars()
        .filter(|ch| !matches!(ch, '\u{200c}' | '\u{200d}'))
        .nfkc()
        .flat_map(char::to_uppercase)
        .nfkc()
        .collect()
}

/// The displayed name alone cannot distinguish recipients. Every displayed
/// non-link People row participates, even a row that is itself read-only.
pub(super) fn access_unique_change_role(
    overview: &LibraryAccessOverview,
    index: usize,
    demo_mutable: bool,
) -> Option<AccessRole> {
    let permission = overview.permissions.get(index)?;
    let role = access_change_role(permission, demo_mutable)?;
    let name = access_name_key(permission.principals.first()?.display_name.as_deref()?);
    if name.is_empty() {
        return None;
    }
    let count = overview
        .permissions
        .iter()
        .filter(|p| p.link.is_none())
        .flat_map(|p| &p.principals)
        .filter(|principal| {
            principal.kind == AccessPrincipalKind::Person
                && principal
                    .display_name
                    .as_ref()
                    .is_some_and(|other| access_name_key(other) == name)
        })
        .take(2)
        .count();
    (count == 1).then_some(role)
}

#[derive(Clone, Copy, Default)]
pub(super) struct AccessActions<'a> {
    pub writable: bool,
    pub changing: bool,
    pub demo_mutable: Option<usize>,
    pub revision: u64,
    pub notice: Option<&'a str>,
}

/// Classic Manage Access ordering follows Microsoft's published reference:
/// https://techcommunity.microsoft.com/blog/microsoftmissioncriticalblog/the-new-sharing-experience-is-coming-to-sharepoint-online-what-admins-need-to-kn/4539859
/// This foundation shows only the returned subset, without claiming edit rights.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_access_overview(
    entry: &DriveEntry,
    demo: bool,
    state: AccessOverviewView<'_>,
    tab: AccessTab,
    search: &Entity<InputState>,
    query: &str,
    can_open_sharepoint: bool,
    actions: AccessActions<'_>,
    run: &SharedRun,
) -> AnyElement {
    let close_run = run.clone();
    let open_run = run.clone();
    let title = h_flex()
        .w_full()
        .items_center()
        .gap(px(8.))
        .child(
            read_heading("access-title", tr("shared_tab.access_overview"))
                .flex_1()
                .min_w_0()
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD),
        )
        .when(demo, |row| {
            row.child(
                div()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(tr("title_bar.demo")),
            )
        })
        .child(
            Button::new("access-overview-close")
                .ghost()
                .compact()
                .icon(IconName::X)
                .label(tr("common.close"))
                .disabled(actions.changing)
                .tab_stop(true)
                .on_click(move |_, window, cx| {
                    close_run(SharedCommand::CloseAccessOverview, window, cx)
                }),
        );
    let body = match state {
        AccessOverviewView::Loading => read_news("access-loading", tr("shared_tab.access_loading"))
            .text_color(theme::text_muted())
            .into_any_element(),
        AccessOverviewView::Failed(message) => read_news("access-problem", message.to_owned())
            .text_color(theme::text_muted())
            .into_any_element(),
        AccessOverviewView::Ready(overview) => {
            let rows = access_display_rows(overview);
            let tabs = h_flex().w_full().gap(px(12.)).children(
                [
                    (
                        AccessTab::People,
                        "access-people",
                        "shared_tab.access_people",
                    ),
                    (
                        AccessTab::Groups,
                        "access-groups",
                        "shared_tab.access_groups",
                    ),
                    (AccessTab::Links, "access-links", "shared_tab.access_links"),
                ]
                .into_iter()
                .map(|(value, id, key)| {
                    let count = rows.iter().filter(|row| row.tab == Some(value)).count();
                    let run = run.clone();
                    Button::new(id)
                        .ghost()
                        .compact()
                        .tab_stop(true)
                        .label(format!("{} · {count}", tr(key)))
                        .when(tab == value, |button| button.primary())
                        .toggled(tab == value)
                        .on_click(move |_, window, cx| {
                            run(SharedCommand::AccessTab(value), window, cx)
                        })
                }),
            );
            let query = query.trim().to_lowercase();
            let matches = |row: &AccessDisplayRow| access_row_matches(row, &query);
            let visible = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.tab == Some(tab) && matches(row))
                .collect::<Vec<_>>();
            // Unclassified records stay visible in People as a separate section,
            // not in its count. A missing grant is not evidence of no access.
            let unknown = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.tab.is_none() && matches(row))
                .collect::<Vec<_>>();
            let row_view = |(place, row): (usize, &AccessDisplayRow)| {
                let glyph = match row.tab {
                    Some(AccessTab::People) => IconName::UserRound,
                    Some(AccessTab::Groups) => IconName::Users,
                    Some(AccessTab::Links) => IconName::Link,
                    None => IconName::Users,
                };
                let index = row.permission_index;
                let role = actions
                    .writable
                    .then(|| {
                        access_unique_change_role(
                            overview,
                            index,
                            demo && actions.demo_mutable == Some(index),
                        )
                    })
                    .flatten();
                let role_view = if let Some(role) = role {
                    let run = run.clone();
                    let revision = actions.revision;
                    div()
                        .debug_selector(move || format!("access-role-{index}").into())
                        .child(
                            Button::new(("access-role", index))
                                .ghost()
                                .compact()
                                .tab_stop(true)
                                .label(row.roles.clone())
                                .accessibility_label(counted(&row.name, &row.roles))
                                .icon(IconName::ChevronDown)
                                .dropdown_menu(move |menu, _, _| {
                                    let mut menu = menu;
                                    for (choice, label, glyph) in [
                                        (
                                            PermissionChange::Write,
                                            "shared_tab.access_edit",
                                            IconName::Pencil,
                                        ),
                                        (
                                            PermissionChange::Read,
                                            "shared_tab.access_view",
                                            IconName::Eye,
                                        ),
                                        (
                                            PermissionChange::Remove,
                                            "shared_tab.access_remove_direct",
                                            IconName::Trash,
                                        ),
                                    ] {
                                        if (choice == PermissionChange::Read
                                            && role == AccessRole::Read)
                                            || (choice == PermissionChange::Write
                                                && role == AccessRole::Write)
                                        {
                                            continue;
                                        }
                                        let run = run.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(tr(label))
                                                .icon(menu_icon(glyph))
                                                .on_click(move |_, window, cx| {
                                                    run(
                                                        SharedCommand::AccessChange(
                                                            index, revision, choice,
                                                        ),
                                                        window,
                                                        cx,
                                                    )
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex_none()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(row.roles.clone())
                        .into_any_element()
                };
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .py(px(9.))
                    .child(icon(glyph, 18., theme::text_muted()))
                    .child(
                        v_flex()
                            .id(("access-record", place))
                            .text_reading(joined([
                                row.name.clone(),
                                row.detail.clone(),
                                // The button beside it has the role a person can change.
                                if role.is_none() {
                                    row.roles.clone()
                                } else {
                                    Default::default()
                                },
                            ]))
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(div().child(row.name.clone()))
                            .when(!row.detail.is_empty(), |column| {
                                column.child(
                                    div()
                                        .text_size(theme::text_caption())
                                        .text_color(theme::text_muted())
                                        .child(row.detail.clone()),
                                )
                            }),
                    )
                    .child(role_view)
            };
            v_flex()
                .size_full()
                .gap(px(10.))
                .child(tabs)
                .child(Input::new(search).aria_label(tr("shared_tab.access_search")))
                .child(
                    v_flex()
                        .id("access-overview-records")
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .when(
                            visible.is_empty() && (tab != AccessTab::People || unknown.is_empty()),
                            |list| {
                                let note = if rows.is_empty() {
                                    "shared_tab.access_empty"
                                } else {
                                    "shared_tab.access_no_match"
                                };
                                list.child(
                                    read_news("access-empty", tr(note))
                                        .text_color(theme::text_muted()),
                                )
                            },
                        )
                        .children(visible.into_iter().map(row_view))
                        .when(tab == AccessTab::People && !unknown.is_empty(), |list| {
                            list.child(
                                read_heading("access-unknown", tr("common.unknown"))
                                    .pt(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .children(unknown.into_iter().map(row_view))
                        }),
                )
                .into_any_element()
        }
    };
    // Compact classic panel in the existing guarded Shared surface; no
    // actionable permission controls are implied by the returned subset.
    div()
        .id("access-overview")
        .debug_selector(|| "access-overview".into())
        .size_full()
        .p(px(SIDE_PADDING))
        .flex()
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .w_full()
                .max_w(px(446.))
                .h_full()
                .max_h(px(609.))
                .min_h_0()
                .p(px(12.))
                .gap(px(10.))
                .rounded(px(8.))
                .bg(theme::surface())
                .child(title)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .child(library_entry_badge(entry))
                        .child(
                            read_text("access-file", entry.name.clone())
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        ),
                )
                .child(
                    Button::new("access-open-sharepoint")
                        .ghost()
                        .compact()
                        .icon(IconName::ExternalLink)
                        .label(tr("shared_tab.access_open_sharepoint"))
                        .disabled(!can_open_sharepoint || actions.changing)
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            open_run(SharedCommand::OpenAccessInSharePoint, window, cx)
                        }),
                )
                .child(
                    read_text("access-disclaimer", tr("shared_tab.access_disclaimer"))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted()),
                )
                .children(actions.notice.map(|notice| {
                    read_news("library-access-notice", notice.to_owned())
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                }))
                .child(v_flex().flex_1().min_h_0().w_full().child(body)),
        )
        .into_any_element()
}

fn folder_color_items(
    menu: PopupMenu,
    current: Option<u8>,
    run: &SharedRun,
    command: impl Fn(u8) -> SharedCommand,
) -> PopupMenu {
    (0u8..)
        .zip(FOLDER_COLORS.iter().zip(FOLDER_COLOR_NAMES))
        .fold(
            menu.check_side(Side::Right),
            |menu, (index, (rgb, name))| {
                let (run, command) = (run.clone(), command(index));
                menu.item(
                    PopupMenuItem::new(tr(name))
                        .icon(menu_icon(IconName::Folder).text_color(theme::color(*rgb)))
                        .checked(current == Some(index))
                        .on_click(move |_, window, cx| run(command, window, cx)),
                )
            },
        )
}

const FOLDER_COLOR_NAMES: [&str; 16] = [
    "shared_tab.color_yellow",
    "shared_tab.color_red",
    "shared_tab.color_orange",
    "shared_tab.color_green",
    "shared_tab.color_teal",
    "shared_tab.color_blue",
    "shared_tab.color_purple",
    "shared_tab.color_pink",
    "shared_tab.color_gray",
    "shared_tab.color_light_red",
    "shared_tab.color_light_orange",
    "shared_tab.color_light_green",
    "shared_tab.color_light_teal",
    "shared_tab.color_light_blue",
    "shared_tab.color_light_purple",
    "shared_tab.color_light_pink",
];

const FOLDER_COLORS: [u32; 16] = [
    0xffce3c, 0xe73e29, 0xee7110, 0x3f9f4a, 0x27938e, 0x1e84d0, 0x9a61c7, 0xcc53b4, 0xb0b7ba,
    0xffbcb2, 0xffbf84, 0x8ed290, 0x7ad1cd, 0x86c8f7, 0xd4aff6, 0xf7aae7,
];

fn folder_color_word(entry: &DriveEntry) -> Option<String> {
    let color = usize::from(entry.folder_color?);
    let name = FOLDER_COLOR_NAMES
        .get(color)
        .filter(|_| entry.is_folder())?;
    Some(tr(name))
}

fn sharepoint_folder_color(entry: &DriveEntry, shade: theme::Shade) -> Option<u32> {
    if !entry.is_folder() || shade == theme::Shade::HighContrast {
        return None;
    }
    FOLDER_COLORS.get(usize::from(entry.folder_color?)).copied()
}

fn relative_luminance(rgb: u32) -> f64 {
    let linear = |shift: u32| {
        let channel = f64::from((rgb >> shift) & 0xffu32) / 255.;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

fn folder_badge_ink(rgb: u32) -> u32 {
    let luminance = relative_luminance(rgb);
    if (luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05) {
        0x000000
    } else {
        0xffffff
    }
}

fn library_entry_badge(entry: &DriveEntry) -> Div {
    match sharepoint_folder_color(entry, theme::shade()) {
        Some(color) => div()
            .size(px(BADGE_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .bg(theme::color(color))
            .child(icon(
                IconName::Folder,
                18.,
                theme::color(folder_badge_ink(color)),
            )),
        None => entry_badge(entry),
    }
}

fn entry_words(entry: &DriveEntry, download: Option<&str>) -> String {
    let folder = entry.is_folder().then(|| tr("shared_tab.upload_folder"));
    let detail = |name: &str, text: String| {
        if text.is_empty() {
            return text;
        }
        counted(&tr(name), text)
    };
    joined([
        entry.name.clone(),
        folder.unwrap_or_default(),
        folder_color_word(entry).unwrap_or_default(),
        download.unwrap_or_default().to_owned(),
        detail("shared_tab.modified", modified_text(entry)),
        detail(
            "shared_tab.modified_by",
            entry.modified_by.clone().unwrap_or_default(),
        ),
        size_label(entry),
    ])
}

fn entry_row(
    index: usize,
    entry: &DriveEntry,
    selected: bool,
    download: Option<String>,
    generation: u64,
    mutation_generation: Option<u64>,
    folder_archive: bool,
    selectable_folder: bool,
    access_overview: bool,
    focus: RowFocus,
    run: &SharedRun,
) -> impl IntoElement {
    let folder = entry.is_folder();
    let folder_color = folder.then_some(entry.folder_color);
    let select = run.clone();
    let (open_run, menu_run, more_run) = (run.clone(), run.clone(), run.clone());
    let press_run = run.clone();
    // Not the whole row: macOS leaves out the checkbox and the menu inside a button.
    let name = h_flex()
        .id(("library-name", index))
        .button_named(entry_words(entry, download.as_deref()))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            press_run(SharedCommand::Open(index, generation), window, cx)
        })
        .when(focus.has_keys, |name| name.aria_active_descendant())
        .flex_1()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .child(library_entry_badge(entry))
        .child(
            div()
                .truncate()
                .text_size(theme::text_label())
                .text_color(theme::text())
                .child(entry.name.clone()),
        )
        .children(download.map(|label| {
            div()
                .flex_none()
                .text_size(theme::text_caption())
                .text_color(theme::accent_text())
                .child(label)
        }));
    h_flex()
        .id(ElementId::NamedInteger("library-row".into(), index as u64))
        .w_full()
        .flex_none()
        .h(px(ROW_HEIGHT))
        .px(px(SIDE_PADDING))
        .gap(px(12.))
        .items_center()
        .cursor_pointer()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .when(selected, |row| row.bg(theme::selection()))
        .hover(|row| row.bg(theme::row_hover()))
        .on_click(move |_, window, cx| open_run(SharedCommand::Open(index, generation), window, cx))
        .child(
            div()
                .w_4()
                .flex_none()
                .when(!folder || selectable_folder, |cell| {
                    cell.child(
                        Checkbox::new(("library-check", index))
                            .accessibility_label(entry.name.clone())
                            .checked(selected)
                            .tab_stop(focus.is_chosen)
                            .on_change(move |checked, window, cx| {
                                cx.stop_propagation();
                                select(
                                    SharedCommand::SelectFile(index, *checked, generation),
                                    window,
                                    cx,
                                );
                            }),
                    )
                }),
        )
        .child(name)
        .child(
            div()
                .id(("library-more-cell", index))
                .flex_none()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(("library-more", index))
                        .icon(IconName::Ellipsis)
                        .ghost()
                        .size(px(28.))
                        .rounded(px(7.))
                        .tooltip(tr("card.more_actions"))
                        .accessibility_label(format!("{}: {}", tr("card.more_actions"), entry.name))
                        .tab_stop(focus.is_chosen)
                        .dropdown_menu(move |popup, window, cx| {
                            library_row_menu(
                                popup,
                                folder_color,
                                folder_archive,
                                access_overview,
                                index,
                                generation,
                                mutation_generation,
                                &more_run,
                                window,
                                cx,
                            )
                        }),
                ),
        )
        .child(column(Some(MODIFIED_WIDTH)).child(modified_text(entry)))
        .child(column(Some(MODIFIED_BY_WIDTH)).child(entry.modified_by.clone().unwrap_or_default()))
        .child(column(Some(SIZE_WIDTH)).child(size_label(entry)))
        .context_menu(move |popup, window, cx| {
            library_row_menu(
                popup,
                folder_color,
                folder_archive,
                access_overview,
                index,
                generation,
                mutation_generation,
                &menu_run,
                window,
                cx,
            )
        })
}

fn skeleton_rows() -> impl IntoElement {
    let loading = announcement("library-loading", tr("shared_tab.messages_loading"));
    let rows = (0..SKELETON_ROWS).map(|index| {
        let bar = |width: f32| {
            div()
                .h(px(10.))
                .w(px(width))
                .rounded(px(5.))
                .bg(theme::surface_raised())
        };
        h_flex()
            .id(ElementId::NamedInteger(
                "library-skeleton".into(),
                index as u64,
            ))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(SIDE_PADDING))
            .gap(px(12.))
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .size(px(BADGE_SIZE))
                            .rounded(px(7.))
                            .bg(theme::surface_raised()),
                    )
                    .child(bar(140. + 30. * (index % 3) as f32)),
            )
            .child(column(Some(MODIFIED_WIDTH)).child(bar(50.)))
            .child(column(Some(MODIFIED_BY_WIDTH)).child(bar(90.)))
            .child(column(Some(SIZE_WIDTH)).child(bar(40.)))
    });
    v_flex().relative().w_full().children(rows).child(loading)
}

fn centered() -> Div {
    div()
        .w_full()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .px(px(SIDE_PADDING))
        .text_center()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

fn centered_note(text: Stateful<Div>) -> Div {
    centered().child(text.min_w_0())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyMessagesCopy {
    Note(&'static str),
    TitleHint {
        title: &'static str,
        hint: &'static str,
    },
}

/// A channel keeps the channel sentence. A chat names the chat, and Files or Links
/// name that filter. A search with no hit stays the shared "no matches" line.
fn empty_messages_copy(has_library: bool, query: &str, filter: MessageFilter) -> EmptyMessagesCopy {
    if !query.trim().is_empty() {
        return EmptyMessagesCopy::Note("sidebar.filter.no_matches");
    }
    if has_library {
        return EmptyMessagesCopy::Note("shared_tab.empty_messages");
    }
    match filter {
        MessageFilter::All => EmptyMessagesCopy::TitleHint {
            title: "shared_tab.empty_chat",
            hint: "shared_tab.empty_chat_hint",
        },
        MessageFilter::Files => EmptyMessagesCopy::TitleHint {
            title: "shared_tab.empty_chat_files",
            hint: "shared_tab.empty_chat_files_hint",
        },
        MessageFilter::Links => EmptyMessagesCopy::TitleHint {
            title: "shared_tab.empty_chat_links",
            hint: "shared_tab.empty_chat_links_hint",
        },
    }
}

fn empty_messages_note(view: &MessagesView<'_>, run: &SharedRun) -> Div {
    let base = match empty_messages_copy(view.has_library, view.query, view.filter) {
        EmptyMessagesCopy::Note(key) => {
            let said = !view.query.trim().is_empty();
            centered_note(
                read_text("shared-empty", tr(key)).when(said, |note| note.aria_live_polite()),
            )
        }
        EmptyMessagesCopy::TitleHint { title, hint } => centered()
            .flex_col()
            .gap(px(4.))
            .child(read_text("shared-empty", tr(title)).min_w_0())
            .child(
                read_text("shared-empty-hint", tr(hint))
                    .min_w_0()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted()),
            ),
    };
    if view.cache_can_expand {
        return base;
    }
    let generation = view.generation;
    if view.server_loading {
        return base.child(
            h_flex()
                .mt(px(8.))
                .justify_center()
                .items_center()
                .gap(px(8.))
                .child(app_ui_kit::spinner::spinner(16.))
                .child(read_news(
                    "shared-loading",
                    tr("shared_tab.messages_loading"),
                )),
        );
    }
    if view.server_failed {
        let retry = run.clone();
        return base.child(
            h_flex()
                .mt(px(8.))
                .justify_center()
                .items_center()
                .gap(px(8.))
                .child(read_news("shared-problem", tr("shared_tab.messages_error")))
                .child(
                    Button::new("shared-server-history-retry")
                        .ghost()
                        .compact()
                        .label(tr("common.retry"))
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            retry(SharedCommand::LoadOlderHistory(generation), window, cx);
                        }),
                ),
        );
    }
    if view.server_can_load_older {
        let load = run.clone();
        let label = if view.query.trim().is_empty() {
            tr("shared_tab.load_older_messages")
        } else {
            tr("shared_tab.search_older_messages")
        };
        return base.child(
            Button::new("shared-search-older-server")
                .mt(px(8.))
                .ghost()
                .compact()
                .label(label)
                .tab_stop(true)
                .on_click(move |_, window, cx| {
                    load(SharedCommand::LoadOlderHistory(generation), window, cx);
                }),
        );
    }
    base
}

fn new_folder_row(input: &Entity<InputState>, renaming: bool) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .pb(px(8.))
        .gap(px(8.))
        .items_center()
        .child(icon(
            if renaming {
                IconName::Pencil
            } else {
                IconName::Folder
            },
            18.,
            theme::accent_text(),
        ))
        .child(
            div()
                .w(px(NEW_FOLDER_WIDTH))
                .h(px(30.))
                .px(px(2.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .bg(theme::surface())
                .border_1()
                .border_color(theme::accent())
                .child(
                    Input::new(input)
                        .appearance(false)
                        .bordered(false)
                        .aria_label(tr(if renaming {
                            "shared_tab.rename"
                        } else {
                            "shared_tab.upload_folder"
                        })),
                ),
        )
        .child(
            read_text(
                "library-name-hint",
                tr(if renaming {
                    "shared_tab.rename_hint"
                } else {
                    "shared_tab.create_hint"
                }),
            )
            .text_size(theme::text_caption())
            .text_color(theme::text_faint()),
        )
}

fn search_control(
    input: Option<&Entity<InputState>>,
    scope: SharedScope,
    run: &SharedRun,
) -> AnyElement {
    let label = tr(match scope {
        SharedScope::Library => "shared_tab.filter_folder",
        SharedScope::Messages => "shared_tab.search_shared",
    });
    let toggle = run.clone();
    if let Some(input) = input {
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(theme::surface_raised())
                    .child(icon(IconName::Search, 14., theme::text_muted()))
                    .child(
                        Input::new(input)
                            .appearance(false)
                            .bordered(false)
                            .aria_label(label),
                    ),
            )
            .child(
                Button::new("shared-close-search")
                    .ghost()
                    .compact()
                    .icon(IconName::X)
                    .accessibility_label(tr("common.cancel"))
                    .tab_stop(true)
                    .on_click(move |_, window, cx| toggle(SharedCommand::ToggleSearch, window, cx)),
            )
            .into_any_element()
    } else {
        Button::new("shared-open-search")
            .ghost()
            .compact()
            .icon(IconName::Search)
            .label(label)
            .tab_stop(true)
            .on_click(move |_, window, cx| toggle(SharedCommand::ToggleSearch, window, cx))
            .into_any_element()
    }
}

fn sort_label(field: LibrarySortField) -> String {
    tr(match field {
        LibrarySortField::Name => "shared_tab.name",
        LibrarySortField::Type => "shared_tab.sort_type",
        LibrarySortField::Modified => "shared_tab.modified",
        LibrarySortField::ModifiedBy => "shared_tab.modified_by",
        LibrarySortField::Size => "shared_tab.size",
    })
}

fn direction_label(descending: bool) -> String {
    tr(if descending {
        "shared_tab.sort_descending"
    } else {
        "shared_tab.sort_ascending"
    })
}

fn sort_control(sort: LibrarySort, run: &SharedRun) -> impl IntoElement {
    let run = run.clone();
    let label = format!("{} · {}", tr("shared_tab.sort"), sort_label(sort.field));
    Button::new("library-sort")
        .ghost()
        .compact()
        .icon(if sort.descending {
            IconName::ArrowDown
        } else {
            IconName::ArrowUp
        })
        .label(label.clone())
        .accessibility_label(format!("{} · {}", label, direction_label(sort.descending)))
        .tab_stop(true)
        .dropdown_menu(move |mut popup, _, _| {
            for field in [
                LibrarySortField::Name,
                LibrarySortField::Type,
                LibrarySortField::Modified,
                LibrarySortField::ModifiedBy,
                LibrarySortField::Size,
            ] {
                let run = run.clone();
                popup = popup.item(
                    PopupMenuItem::new(sort_label(field))
                        .checked(sort.field == field)
                        .on_click(move |_, window, cx| run(SharedCommand::Sort(field), window, cx)),
                );
            }
            popup = popup.separator();
            for descending in [false, true] {
                let run = run.clone();
                popup = popup.item(
                    PopupMenuItem::new(direction_label(descending))
                        .checked(sort.descending == descending)
                        .on_click(move |_, window, cx| {
                            run(SharedCommand::SortDirection(descending), window, cx)
                        }),
                );
            }
            popup
        })
}

fn library_controls(view: &LibraryView, run: &SharedRun) -> Div {
    let refresh = run.clone();
    h_flex()
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .pb(px(6.))
        .gap(px(6.))
        .child(search_control(view.search, SharedScope::Library, run))
        .child(div().flex_1())
        .child(sort_control(view.sort, run))
        .child(
            Button::new("library-refresh")
                .ghost()
                .compact()
                .icon(IconName::RefreshCw)
                .tooltip(tr("shared_tab.refresh"))
                .accessibility_label(tr("shared_tab.refresh"))
                .tab_stop(true)
                .disabled(matches!(view.listing, Listing::Loading))
                .on_click(move |_, window, cx| refresh(SharedCommand::Retry, window, cx)),
        )
}

pub fn render_library(view: LibraryView, run: &SharedRun) -> AnyElement {
    let entries = match view.listing {
        Listing::Ready(entries) => entries.as_slice(),
        _ => &[],
    };
    let rows = &view.rows;
    let files = rows
        .iter()
        .filter(|(_, place)| !entries[place.source].is_folder())
        .count();
    let selected_files = rows
        .iter()
        .map(|(_, place)| place.source)
        .filter(|index| view.selected.contains(index) && !entries[*index].is_folder())
        .count();
    let includes_folder = view
        .selected
        .iter()
        .any(|&index| entries.get(index).is_some_and(DriveEntry::is_folder));
    let toolbar = view.path.map(|path| {
        if !view.selected.is_empty() {
            let copy = run.clone();
            let download = run.clone();
            let move_selected = run.clone();
            let copy_selected = run.clone();
            let delete = run.clone();
            let generation = view.generation;
            let can_copy = !includes_folder
                && view.selected.iter().all(|&index| {
                    entries
                        .get(index)
                        .is_some_and(|entry| !entry.web_url.trim().is_empty())
                });
            return h_flex()
                .gap(px(4.))
                .child(
                    Button::new("library-copy-links")
                        .ghost()
                        .compact()
                        .icon(IconName::Link)
                        .label(tr_with(
                            "shared_tab.copy_links",
                            &[("count", &view.selected.len().to_string())],
                        ))
                        .disabled(!can_copy)
                        .on_click(move |_, window, cx| {
                            copy(SharedCommand::CopySelectedLinks(generation), window, cx)
                        }),
                )
                .child(if includes_folder {
                    Button::new("library-download-selected-archive")
                        .ghost()
                        .compact()
                        .icon(IconName::Download)
                        .label(tr(if view.preparing_selected_archive {
                            "shared_tab.selected_archive_preparing"
                        } else {
                            "shared_tab.selected_archive_download"
                        }))
                        .tooltip(if view.can_download_selected_archive {
                            tr("shared_tab.selected_archive_hint")
                        } else {
                            tr("shared_tab.selected_archive_unavailable")
                        })
                        .disabled(
                            view.preparing_selected_archive || !view.can_download_selected_archive,
                        )
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            download(
                                SharedCommand::DownloadSelectedArchive(generation),
                                window,
                                cx,
                            )
                        })
                        .into_any_element()
                } else {
                    Button::new("library-download-selected")
                        .ghost()
                        .compact()
                        .icon(IconName::Download)
                        .label(tr_with(
                            "shared_tab.bulk_download",
                            &[("count", &view.selected.len().to_string())],
                        ))
                        .tooltip(if view.selected.len() > MAX_BULK_DOWNLOAD_FILES {
                            tr_with(
                                "shared_tab.bulk_limit",
                                &[("count", &MAX_BULK_DOWNLOAD_FILES.to_string())],
                            )
                        } else if !view.can_download_selected {
                            tr("shared_tab.bulk_unavailable")
                        } else {
                            tr("shared_tab.bulk_download_hint")
                        })
                        .disabled(!view.can_download_selected)
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            download(SharedCommand::DownloadSelected(generation), window, cx)
                        })
                        .into_any_element()
                })
                .child(
                    Button::new("library-move-selected")
                        .ghost()
                        .compact()
                        .icon(IconName::ArrowRight)
                        .label(format!(
                            "{} ({})",
                            tr("shared_tab.move_to"),
                            view.selected.len()
                        ))
                        .disabled(!view.can_move_selected)
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            move_selected(SharedCommand::MoveSelected(generation), window, cx)
                        }),
                )
                .child(
                    Button::new("library-copy-selected")
                        .ghost()
                        .compact()
                        .icon(IconName::Copy)
                        .label(format!(
                            "{} ({})",
                            tr("shared_tab.copy_to"),
                            view.selected.len()
                        ))
                        .disabled(!view.can_copy_selected)
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            copy_selected(SharedCommand::CopySelected(generation), window, cx)
                        }),
                )
                .child(
                    Button::new("library-delete-selected")
                        .ghost()
                        .compact()
                        .icon(IconName::Trash)
                        .label(format!("{} ({})", tr("common.delete"), view.selected.len()))
                        .tooltip(if view.selected.len() > MAX_BULK_DOWNLOAD_FILES {
                            tr_with(
                                "shared_tab.bulk_limit",
                                &[("count", &MAX_BULK_DOWNLOAD_FILES.to_string())],
                            )
                        } else if !view.can_delete_selected {
                            tr("shared_tab.item_changed")
                        } else {
                            tr("shared_tab.bulk_delete_body")
                        })
                        .disabled(includes_folder || !view.can_delete_selected)
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            delete(SharedCommand::DeleteSelected(generation), window, cx)
                        }),
                )
                .child(tool_button(
                    "library-clear",
                    tr("common.cancel"),
                    IconName::X,
                    SharedCommand::ClearSelection(generation),
                    run,
                ))
                .into_any_element();
        }
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .items_center()
            .child(crumb_trail(path, run))
            .when(view.can_write, |bar| bar.child(new_button(run)))
            .when(view.can_write, |bar| bar.child(upload_button(run)))
            .when_some(view.bulk_delete_operation, |bar, operation| {
                bar.child(tool_button(
                    "library-cancel-bulk-delete-running",
                    tr("common.cancel"),
                    IconName::X,
                    SharedCommand::CancelBulkDelete(operation),
                    run,
                ))
            })
            .child(tool_button(
                "library-open-sharepoint",
                tr("shared_tab.open_sharepoint"),
                IconName::ExternalLink,
                SharedCommand::OpenSharePoint,
                run,
            ))
            .into_any_element()
    });
    let body = match view.listing {
        Listing::Loading => skeleton_rows().into_any_element(),
        Listing::Failed(reason) => {
            let retry = run.clone();
            centered()
                .flex_col()
                .gap(px(8.))
                .child(
                    read_news(
                        "library-problem",
                        tr_with("shared_tab.load_failed", &[("reason", reason)]),
                    )
                    .text_color(theme::red_soft()),
                )
                .child(
                    Button::new("library-retry")
                        .ghost()
                        .compact()
                        .label(tr("common.retry"))
                        .on_click(move |_, window, cx| retry(SharedCommand::Retry, window, cx)),
                )
                .into_any_element()
        }
        Listing::Ready(entries) if entries.is_empty() => {
            centered_note(read_news("library-empty", tr("shared_tab.empty_library")))
                .into_any_element()
        }
        Listing::Ready(_) if rows.is_empty() => {
            centered_note(read_news("library-empty", tr("sidebar.filter.no_matches")))
                .into_any_element()
        }
        Listing::Ready(entries) => v_flex()
            .id("library-rows")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .track_scroll(view.scroll)
            .children(rows.iter().map(|(key, place)| {
                let index = place.source;
                let entry = &entries[index];
                let download = view
                    .download_states
                    .get(index)
                    .and_then(|state| download_label(state.as_ref()));
                let generation = (view.writable
                    && view
                        .path
                        .is_some_and(|path| entry.can_modify_in(path.current())))
                .then_some(view.generation);
                view.keys.row(key, |focus| {
                    entry_row(
                        index,
                        entry,
                        view.selected.contains(&index),
                        download,
                        view.generation,
                        generation,
                        view.folder_archive_available
                            && entry.is_folder()
                            && view
                                .path
                                .is_some_and(|path| entry.can_modify_in(path.current())),
                        view.selected_archive_available
                            && entry.is_folder()
                            && view
                                .path
                                .is_some_and(|path| entry.can_modify_in(path.current())),
                        view.access_overview_available
                            && !entry.is_folder()
                            && view.path.is_some_and(|path| {
                                let parent = path.current();
                                entry.drive_id == parent.drive_id
                                    && entry.parent_item_id.as_deref()
                                        == Some(parent.item_id.as_str())
                                    && entry.id != parent.item_id
                            }),
                        focus,
                        run,
                    )
                    .into_any_element()
                })
            }))
            .into_any_element(),
    };
    v_flex()
        .size_full()
        .child(header(SharedScope::Library, true, toolbar, run))
        .child(library_controls(&view, run))
        .children(
            view.new_folder
                .map(|input| new_folder_row(input, view.renaming)),
        )
        .children(view.status.map(|status| {
            read_text("library-status", status.to_owned())
                .px(px(SIDE_PADDING))
                .pb(px(6.))
                .text_size(theme::text_small())
                .text_color(theme::accent_text())
        }))
        .child(column_header(
            files,
            selected_files,
            view.selected_archive_available,
            view.generation,
            view.sort,
            run,
        ))
        .child(
            view.keys
                .hold(body, tr("shared_tab.in_library"), !rows.is_empty()),
        )
        .into_any_element()
}

pub(super) fn filter_chip(id: impl Into<ElementId>, label: String, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .px(px(12. - RING_WIDTH))
        .py(px(4. - RING_WIDTH))
        .border(px(RING_WIDTH))
        .focus_visible(|chip| chip.border_color(theme::text()))
        .rounded_full()
        .cursor_pointer()
        .text_size(theme::text_small())
        .bg(if active {
            theme::accent()
        } else {
            theme::surface_raised()
        })
        .text_color(if active {
            theme::on_accent()
        } else {
            theme::text_soft()
        })
        .button_named(label.clone())
        .aria_toggled(active.into())
        .child(label)
}

fn chip(
    id: &'static str,
    label: String,
    active: bool,
    command: SharedCommand,
    run: &SharedRun,
) -> Stateful<Div> {
    let run = run.clone();
    filter_chip(id, label, active).on_press(move |_, window, cx| run(command, window, cx))
}

fn chips(filter: MessageFilter, run: &SharedRun) -> AnyElement {
    h_flex()
        .gap(px(8.))
        .child(chip(
            "shared-filter-all",
            tr("shared_tab.filter_all"),
            filter == MessageFilter::All,
            SharedCommand::Filter(MessageFilter::All),
            run,
        ))
        .child(chip(
            "shared-filter-files",
            tr("shared_tab.filter_files"),
            filter == MessageFilter::Files,
            SharedCommand::Filter(MessageFilter::Files),
            run,
        ))
        .child(chip(
            "shared-filter-links",
            tr("shared_tab.filter_links"),
            filter == MessageFilter::Links,
            SharedCommand::Filter(MessageFilter::Links),
            run,
        ))
        .into_any_element()
}

fn item_badge(item: &SharedItem) -> Div {
    match &item.content {
        SharedContent::File(card) => file_badge(card.kind, BADGE_SIZE),
        SharedContent::Link(_) => div()
            .size(px(BADGE_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .bg(theme::surface_raised())
            .child(icon(IconName::Link, 14., theme::text_muted())),
    }
}

fn message_row_menu(
    popup: PopupMenu,
    index: usize,
    generation: u64,
    is_file: bool,
    can_copy: bool,
    can_add_tab: bool,
    run: &SharedRun,
) -> PopupMenu {
    let item = |label: String, glyph: IconName, action: MessageItemAction| {
        let run = run.clone();
        PopupMenuItem::new(label)
            .icon(menu_icon(glyph))
            .on_click(move |_, window, cx| {
                run(
                    SharedCommand::MessageItem(index, generation, action),
                    window,
                    cx,
                )
            })
    };
    let popup = popup.item(item(
        tr("common.open"),
        IconName::ExternalLink,
        MessageItemAction::Open,
    ));
    let popup = if is_file {
        popup.item(item(
            tr("shared_tab.version_download"),
            IconName::Download,
            MessageItemAction::Download,
        ))
    } else {
        popup
    };
    let popup = if can_copy {
        popup.item(item(
            tr("common.copy_link"),
            IconName::Link,
            MessageItemAction::CopyLink,
        ))
    } else {
        popup
    };
    let popup = if can_add_tab {
        popup.item(item(
            tr("chat_tabs.add"),
            IconName::Plus,
            MessageItemAction::AddTab,
        ))
    } else {
        popup
    };
    popup.item(item(
        tr("search_page.go_to_message"),
        IconName::MessageSquare,
        MessageItemAction::JumpToPost,
    ))
}

pub fn item_row(
    index: usize,
    item: &SharedItem,
    download: Option<String>,
    generation: Option<u64>,
    can_add_tab: bool,
    focus: RowFocus,
    run: &SharedRun,
) -> AnyElement {
    let (open_run, press_run, post_run) = (run.clone(), run.clone(), run.clone());
    let open = generation.map_or(SharedCommand::OpenItem(index), |generation| {
        SharedCommand::MessageItem(index, generation, MessageItemAction::Open)
    });
    let jump = generation.map_or(SharedCommand::JumpToPost(index), |generation| {
        SharedCommand::MessageItem(index, generation, MessageItemAction::JumpToPost)
    });
    let (menu_run, more_run) = (run.clone(), run.clone());
    let can_copy = item.copy_url().is_some();
    let can_add_tab = can_add_tab && can_copy;
    let is_file = matches!(item.content, SharedContent::File(_));
    // A file sent without text has no excerpt, so the jump link needs a label of its own.
    let post = if item.post_label.is_empty() {
        tr("state.reply_excerpt.message")
    } else {
        format!("\u{201c}{}\u{201d}", item.post_label)
    };
    let source = h_flex()
        .gap(px(4.))
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(format!("{} \u{b7}", item.author))
        .child(
            div()
                .id(ElementId::NamedInteger("shared-post".into(), index as u64))
                .truncate()
                .cursor_pointer()
                .hover(|post| post.text_color(theme::accent_text()))
                .button_named(joined([
                    tr("search_page.go_to_message"),
                    item.author.clone(),
                    if item.post_label.is_empty() {
                        String::new()
                    } else {
                        post.clone()
                    },
                ]))
                .on_press(move |_, window, cx| {
                    cx.stop_propagation();
                    post_run(jump, window, cx)
                })
                .child(post),
        );
    let row = h_flex()
        .id(ElementId::NamedInteger("shared-item".into(), index as u64))
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .py(px(6.))
        .gap(px(8.))
        .items_center()
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .on_click(move |_, window, cx| open_run(open, window, cx))
        .child(item_badge(item))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .id(("shared-name", index))
                        .button_named(joined([
                            item.name().to_owned(),
                            item.author.clone(),
                            download.clone().unwrap_or_default(),
                        ]))
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            press_run(open, window, cx)
                        })
                        .when(focus.has_keys, |name| name.aria_active_descendant())
                        .truncate()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(item.name().to_owned()),
                )
                .child(source),
        )
        .children(download.map(|label| {
            div()
                .flex_none()
                .text_size(theme::text_caption())
                .text_color(theme::accent_text())
                .child(label)
        }));
    if let Some(generation) = generation {
        row.child(
            div()
                .id(("shared-item-more-cell", index))
                .flex_none()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(("shared-item-more", index))
                        .icon(IconName::Ellipsis)
                        .ghost()
                        .size(px(28.))
                        .rounded(px(7.))
                        .tooltip(tr("card.more_actions"))
                        .accessibility_label(format!(
                            "{}: {}",
                            tr("card.more_actions"),
                            item.name()
                        ))
                        .tab_stop(focus.is_chosen)
                        .dropdown_menu(move |popup, _, _| {
                            message_row_menu(
                                popup,
                                index,
                                generation,
                                is_file,
                                can_copy,
                                can_add_tab,
                                &more_run,
                            )
                        }),
                ),
        )
        .context_menu(move |popup, _, _| {
            message_row_menu(
                popup,
                index,
                generation,
                is_file,
                can_copy,
                can_add_tab,
                &menu_run,
            )
        })
        .into_any_element()
    } else {
        row.into_any_element()
    }
}

pub fn render_messages(view: MessagesView, run: &SharedRun, cx: &App) -> AnyElement {
    let generation = view.generation;
    let snapshot = view.list.rows(&view);
    let has_files = !snapshot.keyed.is_empty();
    let server_failed_only = view.server_failed && !view.cache_failed;
    let can_add_tab = view.can_add_tab;
    let load_older_label = if view.query.trim().is_empty() {
        tr("shared_tab.load_older_messages")
    } else {
        tr("shared_tab.search_older_messages")
    };
    let body = if snapshot.rows.is_empty() {
        empty_messages_note(&view, run).into_any_element()
    } else {
        let scroll = view.list.scroll();
        let tail = snapshot.rows.len() - 1;
        let rows = snapshot.rows.len();
        let row_run = run.clone();
        let download = view.download.clone();
        let read_aloud = view.read_aloud;
        let nothing_found = nothing_found_yet(&snapshot.rows, view.query);
        let keys = view.keys.clone();
        let draw_row = move |at: usize, cx: &App| {
            let Some(&row) = snapshot.rows.get(at) else {
                return div().into_any_element();
            };
            match row {
                MessageRow::Group(group) => read_heading(
                    SharedString::from(format!("shared-group-{}", group.label())),
                    group.label(),
                )
                .flex_none()
                .px(px(SIDE_PADDING))
                .pt(px(12.))
                .pb(px(4.))
                .text_size(theme::text_caption())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_faint())
                .into_any_element(),
                MessageRow::Item(index) => {
                    let item = &snapshot.source[index];
                    let keyed = &snapshot.keyed;
                    let place = keyed.binary_search_by_key(&at, |(_, place)| place.row);
                    let key = &keyed[place.expect("every file has a key")].0;
                    keys.row(key, |focus| {
                        item_row(
                            index,
                            item,
                            download(item, cx),
                            Some(generation),
                            can_add_tab,
                            focus,
                            &row_run,
                        )
                    })
                }
                MessageRow::More if read_aloud => load_older_button(
                    load_older_label.clone(),
                    SharedCommand::ExpandMessageCache(generation),
                    &row_run,
                ),
                // A one-pixel sentinel marks the end for layout, never
                // presents an extra button or local cache terminology.
                MessageRow::More => div().h(px(1.)).into_any_element(),
                MessageRow::Loading => h_flex()
                    .w_full()
                    .justify_center()
                    .items_center()
                    .gap(px(8.))
                    .py(px(8.))
                    .child(app_ui_kit::spinner::spinner(16.))
                    .child(read_news(
                        "shared-loading",
                        tr("shared_tab.messages_loading"),
                    ))
                    .into_any_element(),
                MessageRow::Failed => {
                    let run = row_run.clone();
                    h_flex()
                        .w_full()
                        .justify_center()
                        .items_center()
                        .gap(px(8.))
                        .py(px(8.))
                        .child(read_news("shared-problem", tr("shared_tab.messages_error")))
                        .child(
                            Button::new("shared-messages-retry")
                                .debug_selector(|| "shared-messages-retry".into())
                                .ghost()
                                .compact()
                                .label(tr("common.retry"))
                                .tab_stop(true)
                                .on_click(move |_, window, cx| {
                                    let command = if server_failed_only {
                                        SharedCommand::LoadOlderHistory(generation)
                                    } else {
                                        SharedCommand::RetryMessageCache(generation)
                                    };
                                    run(command, window, cx);
                                }),
                        )
                        .into_any_element()
                }
                MessageRow::LoadOlderServer => load_older_button(
                    load_older_label.clone(),
                    SharedCommand::LoadOlderHistory(generation),
                    &row_run,
                ),
            }
        };
        if read_aloud {
            return messages_page(
                &view,
                spoken_message_rows(rows, draw_row, nothing_found, view.list, cx),
                has_files,
                run,
            );
        }
        div()
            .id("shared-messages")
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .child(list(scroll.clone(), move |row, _, cx| draw_row(row, cx)).size_full())
            .child(Scrollbar::vertical(&scroll))
            .child({
                let run = run.clone();
                let can_expand = view.cache_can_expand;
                let hinted_width = view.list.hinted_width.clone();
                // This runs after list layout, including the first frame and
                // resizes. A short or empty filtered list therefore extends
                // without requiring a scroll gesture.
                canvas(
                    move |_, _, _| {
                        let viewport = scroll.viewport_bounds();
                        let near_end = can_expand
                            && viewport.size.height > px(0.)
                            && scroll
                                .bounds_for_item(tail)
                                .is_some_and(|bounds| bounds.top() <= viewport.bottom() + px(160.));
                        // GPUI discards height estimates when width changes
                        // (see text_viewer.rs). Restore them once per width.
                        if hinted_width.replace(viewport.size.width) != viewport.size.width {
                            scroll.with_uniform_item_height(px(MESSAGE_ROW_HEIGHT));
                        }
                        near_end
                    },
                    move |_, near_end, window, cx| {
                        if near_end {
                            window.defer(cx, move |window, cx| {
                                run(SharedCommand::ExpandMessageCache(generation), window, cx);
                            });
                        }
                    },
                )
                .absolute()
            })
            .into_any_element()
    };
    messages_page(&view, body, has_files, run)
}

/// Older messages that aren't loaded yet can still have a match.
fn nothing_found_yet(rows: &[MessageRow], query: &str) -> bool {
    let found_or_loading =
        |row: &MessageRow| matches!(row, MessageRow::Item(_) | MessageRow::Loading);
    !query.trim().is_empty() && !rows.iter().any(found_or_loading)
}

/// A screen reader goes from row to row without scrolling, and a list only has the rows on the
/// screen. So all rows are drawn, and a button loads more of them.
fn spoken_message_rows(
    rows: usize,
    draw_row: impl Fn(usize, &App) -> AnyElement,
    nothing_found: bool,
    list: &MessageList,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id("shared-messages")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .track_scroll(&list.spoken_scroll)
        .children((0..rows).map(|row| draw_row(row, cx)))
        .children(
            nothing_found
                .then(|| announcement("shared-nothing-found", tr("sidebar.filter.no_matches"))),
        )
        .into_any_element()
}

fn load_older_button(label: String, command: SharedCommand, run: &SharedRun) -> AnyElement {
    let run = run.clone();
    h_flex()
        .w_full()
        .flex_none()
        .justify_center()
        .items_center()
        .py(px(8.))
        .child(
            Button::new("shared-load-older-server")
                .ghost()
                .compact()
                .label(label)
                .tab_stop(true)
                .on_click(move |_, window, cx| run(command, window, cx)),
        )
        .into_any_element()
}

fn messages_page(
    view: &MessagesView<'_>,
    body: AnyElement,
    has_files: bool,
    run: &SharedRun,
) -> AnyElement {
    v_flex()
        .size_full()
        .child(header(
            SharedScope::Messages,
            view.has_library,
            Some(chips(view.filter, run)),
            run,
        ))
        .child(
            h_flex()
                .w_full()
                .flex_none()
                .px(px(SIDE_PADDING))
                .pb(px(6.))
                .gap(px(4.))
                .child(search_control(view.search, SharedScope::Messages, run))
                .when(view.can_upload, |row| {
                    let run = run.clone();
                    row.child(
                        Button::new("shared-upload")
                            .debug_selector(|| CHAT_UPLOAD_TAG.into())
                            .ghost()
                            .compact()
                            .icon(IconName::Upload)
                            .label(tr("common.upload"))
                            .loading(view.uploading)
                            .disabled(view.uploading)
                            .tab_stop(true)
                            .on_click(move |_, window, cx| {
                                run(SharedCommand::UploadToChat, window, cx)
                            }),
                    )
                }),
        )
        .child(
            view.keys
                .hold(body, tr("shared_tab.in_messages"), has_files),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{
        AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        Styled as _, TestAppContext, Window, div, px,
    };
    use teams_core::DriveEntry;

    use super::{
        AccessOverviewView, EmptyMessagesCopy, FOLDER_COLORS, MessageFilter, ROW_HEIGHT,
        SIDE_PADDING, SharedCommand, SharedRun, empty_messages_copy, entry_row, folder_badge_ink,
        relative_luminance, render_access_overview, sharepoint_folder_color,
    };
    use crate::theme::Shade;

    const CHOSEN: super::RowFocus = super::RowFocus {
        has_keys: false,
        is_chosen: true,
    };

    fn message_rows(items: Vec<crate::channel_files::SharedItem>) -> super::MessageRows {
        use super::{MessageRow, MessageRows};
        use crate::channel_files::{MessageFilter, grouped_items};
        let now = chrono::Utc::now();
        let day = now.date_naive();
        let offset = chrono::FixedOffset::east_opt(0).unwrap();
        let mut rows = Vec::new();
        for (group, indices) in grouped_items(&items, MessageFilter::All, "", day, offset) {
            rows.push(MessageRow::Group(group));
            rows.extend(indices.into_iter().map(MessageRow::Item));
        }
        MessageRows {
            keyed: super::keyed_message_rows(&rows, &items),
            source: Rc::new(items),
            rows,
            generation: 1,
            day,
            offset,
            end: None,
        }
    }

    #[test]
    fn a_file_keeps_its_key_when_another_one_of_its_message_goes() {
        use crate::channel_files::{SharedContent, SharedItem};
        let created_at = chrono::Utc::now();
        let file = |address: &str| SharedItem {
            content: SharedContent::File(teams_core::FileCard {
                name: "Plan.pdf".into(),
                kind: teams_core::FileKind::Pdf,
                content_type: None,
                size: None,
                open_url: address.into(),
            }),
            author: "Priya Nair".into(),
            post_label: String::new(),
            message_id: "message".into(),
            created_at,
        };
        let keys = |addresses: &[&str]| -> Vec<gpui_kit::SharedString> {
            let rows = message_rows(addresses.iter().map(|address| file(address)).collect());
            rows.keyed.iter().map(|(key, _)| key.clone()).collect()
        };
        let all = keys(&["a", "b", "c", "c"]);
        let distinct = all.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct.len(), 4);
        assert_eq!(keys(&["b", "c", "c"]), all[1..]);
    }

    #[test]
    fn a_search_that_found_nothing_yet_is_told_from_one_that_still_loads() {
        use super::{MessageRow, nothing_found_yet};
        for (rows, query, expected) in [
            (vec![MessageRow::More], "zzz", true),
            (vec![MessageRow::LoadOlderServer], "zzz", true),
            (vec![MessageRow::Failed], "zzz", true),
            (vec![MessageRow::Loading], "zzz", false),
            (vec![MessageRow::Item(0), MessageRow::More], "zzz", false),
            (vec![MessageRow::More], " ", false),
        ] {
            assert_eq!(
                nothing_found_yet(&rows, query),
                expected,
                "{rows:?}, {query:?}"
            );
        }
    }

    #[test]
    fn shared_message_list_keeps_anchor_when_older_root_enriches_metadata() {
        use super::{MessageList, MessageRow};
        use crate::channel_files::shared_items;
        use gpui_kit::ListOffset;
        use store::MessageRecord;
        let now = chrono::Utc::now();
        let record = |id: &str, minute: i64, root: Option<&str>| MessageRecord {
            conversation_id: "synthetic-channel".into(),
            message_id: id.into(),
            reply_to_id: root.map(str::to_owned),
            sender_id: None,
            sender_name: Some("Synthetic author".into()),
            created_at: now - chrono::Duration::minutes(minute),
            edited_at: None,
            deleted: false,
            body_html: "<p>Message</p>".into(),
            attachments_json: format!(
                r#"[{{"content_type":"reference","name":"{id}.docx","url":"https://x/{id}.docx","text":null,"size":10}}]"#
            ),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            sender_application_id: None,
            links_json: "[]".into(),
            subject: None,
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        };
        let mut records: Vec<_> = (0..60)
            .map(|index| {
                record(
                    &format!("reply-{index}"),
                    index,
                    matches!(index, 8 | 30 | 53).then_some("older-root"),
                )
            })
            .collect();
        let old = message_rows(shared_items(&records));
        assert_eq!(old.source[30].message_id, "reply-30");
        assert!(old.source[30].post_label.is_empty());
        // Multiple reply rows acquire their parent label when an older root
        // enters the scan, and one existing author name is also enriched.
        records[8].sender_name = Some("Enriched synthetic author".into());
        let mut root = record("older-root", 14 * 24 * 60, None);
        root.subject = Some("Older channel post".into());
        records.push(root);
        let next = message_rows(shared_items(&records));
        for index in [8, 30, 53] {
            assert_ne!(old.source[index], next.source[index]);
            assert_eq!(next.source[index].post_label, "Older channel post");
        }
        assert_eq!(next.source.len(), old.source.len() + 1);
        let list = MessageList::default();
        list.scroll
            .reset_with_uniform_height(old.rows.len(), px(ROW_HEIGHT));
        let anchor = old
            .rows
            .iter()
            .position(|row| *row == MessageRow::Item(30))
            .unwrap();
        list.scroll.scroll_to(ListOffset {
            item_ix: anchor,
            offset_in_item: px(7.),
        });
        list.update_scroll(&old, &next);
        let top = list.scroll.logical_scroll_top();
        assert_eq!(next.rows[top.item_ix], MessageRow::Item(30));
        assert_eq!(top.item_ix, anchor);
        assert_eq!(top.offset_in_item, px(7.));
    }

    #[test]
    fn shared_message_list_anchor_preserves_exact_duplicate_occurrence() {
        use super::{MessageList, MessageRow};
        use crate::channel_files::{SharedContent, SharedItem};
        use gpui_kit::ListOffset;
        let now = chrono::Utc::now();
        let item = |id: &str, url: &str| SharedItem {
            message_id: id.into(),
            content: SharedContent::Link(url.into()),
            author: "Synthetic author".into(),
            post_label: String::new(),
            created_at: now,
        };
        let first = item("same-message", "https://example.test/same");
        let old = message_rows(vec![
            first.clone(),
            item("different-message", "https://example.test/same"),
            first.clone(),
            item("same-message", "https://example.test/different"),
        ]);
        let mut updated = old.source.as_ref().clone();
        updated[0].author = "Updated author".into();
        updated[2].post_label = "New parent label".into();
        updated.insert(0, item("new-message", "https://example.test/new"));
        let next = message_rows(updated);
        let list = MessageList::default();
        list.scroll
            .reset_with_uniform_height(old.rows.len(), px(ROW_HEIGHT));
        let anchor = old
            .rows
            .iter()
            .position(|row| *row == MessageRow::Item(2))
            .unwrap();
        list.scroll.scroll_to(ListOffset {
            item_ix: anchor,
            offset_in_item: px(3.),
        });
        list.update_scroll(&old, &next);
        let top = list.scroll.logical_scroll_top();
        assert_eq!(next.rows[top.item_ix], MessageRow::Item(3));
        assert_eq!(top.item_ix, anchor + 1);
        assert_eq!(top.offset_in_item, px(3.));
    }

    fn entry(name: &str, child_count: Option<u64>, size: u64) -> DriveEntry {
        DriveEntry {
            drive_id: "drive".to_owned(),
            id: format!("id-{name}"),
            name: name.to_owned(),
            web_url: format!("https://x/{name}"),
            size,
            modified_at: None,
            modified_by: None,
            child_count,
            download_url: None,
            parent_item_id: None,
            e_tag: None,
            folder_color: None,
        }
    }

    #[test]
    fn an_empty_chat_shared_tab_names_the_chat_and_a_channel_keeps_the_channel_sentence() {
        assert_eq!(
            empty_messages_copy(false, "", MessageFilter::All),
            EmptyMessagesCopy::TitleHint {
                title: "shared_tab.empty_chat",
                hint: "shared_tab.empty_chat_hint",
            }
        );
        assert_eq!(
            empty_messages_copy(false, "", MessageFilter::Files),
            EmptyMessagesCopy::TitleHint {
                title: "shared_tab.empty_chat_files",
                hint: "shared_tab.empty_chat_files_hint",
            }
        );
        assert_eq!(
            empty_messages_copy(false, "", MessageFilter::Links),
            EmptyMessagesCopy::TitleHint {
                title: "shared_tab.empty_chat_links",
                hint: "shared_tab.empty_chat_links_hint",
            }
        );
        assert_eq!(
            empty_messages_copy(true, "", MessageFilter::Files),
            EmptyMessagesCopy::Note("shared_tab.empty_messages")
        );
        assert_eq!(
            empty_messages_copy(false, "report", MessageFilter::All),
            EmptyMessagesCopy::Note("sidebar.filter.no_matches")
        );
        assert_eq!(
            empty_messages_copy(true, "report", MessageFilter::Links),
            EmptyMessagesCopy::Note("sidebar.filter.no_matches")
        );
    }

    #[test]
    fn folder_color_defaults_for_missing_unknown_or_high_contrast_and_keeps_glyph_contrast() {
        let mut folder = entry("Specs", Some(0), 0);
        assert_eq!(sharepoint_folder_color(&folder, Shade::Dark), None);
        for (index, swatch) in FOLDER_COLORS.iter().enumerate() {
            folder.folder_color = Some(index as u8);
            for shade in [Shade::Dark, Shade::Light] {
                assert_eq!(sharepoint_folder_color(&folder, shade), Some(*swatch));
            }
            assert_eq!(sharepoint_folder_color(&folder, Shade::HighContrast), None);
            let ink = folder_badge_ink(*swatch);
            let a = relative_luminance(ink);
            let b = relative_luminance(*swatch);
            assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
        }
        folder.folder_color = Some(16);
        assert_eq!(sharepoint_folder_color(&folder, Shade::Dark), None);
        let mut file = entry("File.pdf", None, 12);
        file.folder_color = Some(5);
        assert_eq!(sharepoint_folder_color(&file, Shade::Dark), None);
    }

    struct RowHarness {
        entry: DriveEntry,
        commands: Rc<RefCell<Vec<SharedCommand>>>,
        folder_archive: bool,
        selectable_folder: bool,
    }

    impl Render for RowHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let commands = self.commands.clone();
            let run: SharedRun = Rc::new(move |command, _, _| commands.borrow_mut().push(command));
            div().size_full().tab_group().child(entry_row(
                0,
                &self.entry,
                false,
                None,
                42,
                Some(42),
                self.folder_archive,
                self.selectable_folder,
                false,
                CHOSEN,
                &run,
            ))
        }
    }

    fn keyboard_menu_command(
        cx: &mut TestAppContext,
        keys: &str,
        expected: SharedCommand,
        folder_archive: bool,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let commands = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let commands = commands.clone();
            move |_, _| RowHarness {
                entry: serde_json::from_value(serde_json::json!({
                    "id": "demo-folder",
                    "name": "Meeting notes",
                    "folder": {},
                    "parentReference": { "driveId": "demo-drive", "id": "demo-parent" },
                    "eTag": "demo-version"
                }))
                .unwrap(),
                commands,
                folder_archive,
                selectable_folder: false,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        // A folder row has no checkbox. Its More actions button is the tab stop.
        cx.update(|window, cx| window.focus_next(cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            commands.borrow().is_empty(),
            "opening the menu must not open the folder"
        );
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert_eq!(&*commands.borrow(), &[expected]);
    }

    fn selected_folder_checkbox(cx: &mut TestAppContext, keyboard: bool) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let commands = Rc::new(RefCell::new(Vec::new()));
        let (_, cx)=cx.add_window_view({
            let commands=commands.clone();
            move |_,_| RowHarness {
                entry:serde_json::from_value(serde_json::json!({
                    "id":"nonempty-folder","name":"Folder","folder":{"childCount":3},
                    "parentReference":{"driveId":"demo-drive","id":"demo-parent"},"eTag":"demo-version"
                })).unwrap(),
                commands, folder_archive:true, selectable_folder:true,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        if keyboard {
            cx.update(|window, cx| {
                window.focus_next(cx);
                assert!(window.focused(cx).is_some());
                window.draw(cx).clear(cx);
            });
            let keystroke = gpui_kit::Keystroke::parse("space").unwrap();
            cx.simulate_event(gpui_kit::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui_kit::KeyUpEvent { keystroke });
        } else {
            cx.simulate_click(
                gpui_kit::point(px(SIDE_PADDING + 8.), px(ROW_HEIGHT / 2.)),
                gpui_kit::Modifiers::default(),
            );
        }
        cx.run_until_parked();
        assert_eq!(
            &*commands.borrow(),
            &[SharedCommand::SelectFile(0, true, 42)]
        );
    }

    #[gpui_kit::test]
    fn selected_archive_folder_checkbox_pointer_does_not_open_row(cx: &mut TestAppContext) {
        selected_folder_checkbox(cx, false);
    }

    #[gpui_kit::test]
    fn selected_archive_folder_checkbox_keyboard_does_not_open_row(cx: &mut TestAppContext) {
        selected_folder_checkbox(cx, true);
    }

    #[gpui_kit::test]
    fn library_more_actions_share_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down down enter",
            SharedCommand::Share(0, 42),
            false,
        );
    }

    #[gpui_kit::test]
    fn library_more_actions_rename_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down down down down down enter",
            SharedCommand::Rename(0, 42),
            false,
        );
    }

    #[gpui_kit::test]
    fn library_more_actions_folder_color_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down down down down down down left down enter",
            SharedCommand::FolderColor(0, 42, 1),
            false,
        );
    }

    #[gpui_kit::test]
    fn library_more_actions_delete_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down down down down down down down enter",
            SharedCommand::Delete(0, 42),
            false,
        );
    }

    #[gpui_kit::test]
    fn library_more_actions_copy_and_move_are_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down down down enter",
            SharedCommand::Copy(0, 42),
            false,
        );
        keyboard_menu_command(
            cx,
            "down down down down down enter",
            SharedCommand::Move(0, 42),
            false,
        );
    }

    #[gpui_kit::test]
    fn library_more_actions_folder_zip_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down enter",
            SharedCommand::DownloadFolder(0, 42),
            true,
        );
    }
    #[test]
    fn manage_access_duplicate_people_names_are_never_actionable() {
        use super::{AccessRole, access_unique_change_role};
        use teams_core::{
            AccessOrigin, AccessPermission, AccessPrincipal, AccessPrincipalKind,
            LibraryAccessOverview,
        };
        let person = |name: &str, role| AccessPermission {
            roles: vec![role],
            principals: vec![AccessPrincipal {
                kind: AccessPrincipalKind::Person,
                display_name: Some(name.into()),
            }],
            link: None,
            origin: AccessOrigin::Unknown,
            mutation: None,
        };
        for other in [
            "Élodie",
            "éLODIE",
            "E\u{301}lodie",
            "Élo\u{200d}die",
            "Élo\u{200c}die",
        ] {
            let overview = LibraryAccessOverview {
                permissions: vec![
                    person("Élodie", AccessRole::Read),
                    person(other, AccessRole::Read),
                ],
            };
            assert_eq!(access_unique_change_role(&overview, 0, true), None);
            assert_eq!(access_unique_change_role(&overview, 1, true), None);
        }
        let overview = LibraryAccessOverview {
            permissions: vec![
                person("Élodie", AccessRole::Read),
                person("Élodie", AccessRole::Owner),
            ],
        };
        assert_eq!(access_unique_change_role(&overview, 0, true), None);
        let overview = LibraryAccessOverview {
            permissions: vec![
                person("Élodie", AccessRole::Read),
                person("Someone Else", AccessRole::Read),
            ],
        };
        assert_eq!(
            access_unique_change_role(&overview, 0, true),
            Some(AccessRole::Read)
        );
    }

    #[test]
    fn manage_access_tabs_keep_link_recipients_separate_and_unknown_unclassified() {
        use super::{AccessTab, access_change_role, access_display_rows, access_row_matches};
        use teams_core::{
            AccessLink, AccessLinkScope, AccessLinkType, AccessOrigin, AccessPermission,
            AccessPrincipal, AccessPrincipalKind, AccessRole, LibraryAccessOverview,
        };
        let person = AccessPrincipal {
            kind: AccessPrincipalKind::Person,
            display_name: Some("Alex Demo".into()),
        };
        let group = AccessPrincipal {
            kind: AccessPrincipalKind::Group,
            display_name: Some("Project Demo".into()),
        };
        let overview = LibraryAccessOverview {
            permissions: vec![
                AccessPermission {
                    roles: vec![AccessRole::Read],
                    principals: vec![person.clone()],
                    link: None,
                    origin: AccessOrigin::Unknown,
                    mutation: None,
                },
                AccessPermission {
                    roles: vec![AccessRole::Write],
                    principals: vec![group.clone()],
                    link: None,
                    origin: AccessOrigin::Inherited,
                    mutation: None,
                },
                AccessPermission {
                    roles: vec![AccessRole::Read],
                    principals: vec![person, group],
                    link: Some(AccessLink {
                        scope: AccessLinkScope::SpecificPeople,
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
        };
        let rows = access_display_rows(&overview);
        for permission in &overview.permissions {
            assert_eq!(access_change_role(permission, false), None);
        }
        assert_eq!(
            access_change_role(&overview.permissions[0], true),
            Some(AccessRole::Read)
        );
        for permission in &overview.permissions[1..] {
            assert_eq!(access_change_role(permission, true), None);
        }
        let mut owner = overview.permissions[0].clone();
        owner.roles = vec![AccessRole::Owner];
        assert_eq!(access_change_role(&owner, true), None);
        let mut unnamed = overview.permissions[0].clone();
        unnamed.principals[0].display_name = None;
        assert_eq!(access_change_role(&unnamed, true), None);
        assert_eq!(
            rows.iter().map(|row| row.tab).collect::<Vec<_>>(),
            vec![
                Some(AccessTab::People),
                Some(AccessTab::Groups),
                Some(AccessTab::Links),
                None
            ]
        );
        assert!(rows[2].detail.contains("Alex Demo"));
        assert!(rows[2].detail.contains("Project Demo"));
        assert_eq!(rows[0].name, "Alex Demo");
        assert_eq!(rows[1].name, "Project Demo");
        assert!(access_row_matches(&rows[2], "alex"));
        assert!(!access_row_matches(&rows[1], "alex"));
        assert!(access_row_matches(&rows[1], "project"));
        assert!(!access_row_matches(&rows[0], "no result"));
    }

    struct AccessPanelHarness {
        commands: Rc<RefCell<Vec<SharedCommand>>>,
        search: gpui_kit::Entity<super::InputState>,
    }
    impl Render for AccessPanelHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let commands = self.commands.clone();
            let run: SharedRun = Rc::new(move |command, _, _| commands.borrow_mut().push(command));
            div().size_full().tab_group().child(render_access_overview(
                &entry("Report.docx", None, 12),
                false,
                AccessOverviewView::Loading,
                super::AccessTab::People,
                &self.search,
                "",
                false,
                super::AccessActions::default(),
                &run,
            ))
        }
    }

    #[gpui_kit::test]
    fn library_access_overview_close_is_keyboard_reachable(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let commands = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let commands = commands.clone();
            move |window, cx| AccessPanelHarness {
                commands,
                search: cx.new(|cx| super::InputState::new(window, cx)),
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            window.focus_next(cx);
            assert!(window.focused(cx).is_some());
            // Button's keyboard handler is drawn using its current focus
            // state. Match the component's own keyboard activation test.
            window.draw(cx).clear(cx);
        });
        let keystroke = gpui_kit::Keystroke::parse("enter").unwrap();
        cx.simulate_event(gpui_kit::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui_kit::KeyUpEvent { keystroke });
        cx.run_until_parked();
        assert_eq!(&*commands.borrow(), &[SharedCommand::CloseAccessOverview]);
    }

    struct MessageRowHarness {
        item: crate::channel_files::SharedItem,
        commands: Rc<RefCell<Vec<SharedCommand>>>,
    }

    impl Render for MessageRowHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let commands = self.commands.clone();
            let run: SharedRun = Rc::new(move |command, _, _| commands.borrow_mut().push(command));
            div().size_full().tab_group().child(super::item_row(
                0,
                &self.item,
                None,
                Some(42),
                true,
                CHOSEN,
                &run,
            ))
        }
    }

    #[gpui_kit::test]
    fn shared_message_more_actions_copy_link_is_keyboard_reachable(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let commands = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let commands = commands.clone();
            move |_, _| MessageRowHarness {
                item: crate::channel_files::SharedItem {
                    content: crate::channel_files::SharedContent::Link(
                        "https://example.com/test".into(),
                    ),
                    author: "Test".into(),
                    post_label: "Source".into(),
                    message_id: "message".into(),
                    created_at: chrono::Utc::now(),
                },
                commands,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.focus_next(cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            commands.borrow().is_empty(),
            "opening the menu must not also open the message item"
        );
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(
            &*commands.borrow(),
            &[SharedCommand::MessageItem(
                0,
                42,
                super::MessageItemAction::CopyLink
            )]
        );
    }
}

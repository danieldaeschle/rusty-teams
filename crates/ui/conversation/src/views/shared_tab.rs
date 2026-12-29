use std::collections::BTreeSet;
use std::rc::Rc;

use chrono::{Local, Offset as _};
use gpui_kit::assets::IconName;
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
    LibraryPath, LibrarySort, LibrarySortField, MessageFilter, SharedContent, SharedItem,
    grouped_items, size_label, visible_library_indices,
};
use crate::downloads::{DownloadState, MAX_BULK_DOWNLOAD_FILES, percent_label};
use crate::i18n::{tr, tr_with};
use crate::theme;

const SIDE_PADDING: f32 = 20.;
const ROW_HEIGHT: f32 = 40.;
const MODIFIED_WIDTH: f32 = 110.;
const MODIFIED_BY_WIDTH: f32 = 160.;
const SIZE_WIDTH: f32 = 90.;
const SKELETON_ROWS: usize = 6;
const NEW_FOLDER_WIDTH: f32 = 220.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedScope {
    Library,
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageItemAction {
    Open,
    CopyLink,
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
    ToggleSearch,
    Sort(LibrarySortField),
    SortDirection(bool),
    Crumb(usize),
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
    ConfirmSelectedArchive(u64),
    CancelSelectedArchive(u64),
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
}

pub type SharedRun = Rc<dyn Fn(SharedCommand, &mut Window, &mut App)>;

pub enum Listing {
    Loading,
    Failed(String),
    Ready(Vec<DriveEntry>),
}

pub struct LibraryView<'a> {
    pub path: Option<&'a LibraryPath>,
    pub listing: &'a Listing,
    pub selected: &'a BTreeSet<usize>,
    pub can_download_selected: bool,
    pub selected_archive_available: bool,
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

pub struct MessagesView<'a> {
    pub items: &'a [SharedItem],
    pub generation: u64,
    pub filter: MessageFilter,
    pub query: &'a str,
    pub search: Option<&'a Entity<InputState>>,
    pub download_states: Vec<Option<DownloadState>>,
    pub has_library: bool,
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
        .px(px(12.))
        .py(px(4.))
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
        .on_click(move |_, window, cx| run(command, window, cx))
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
                .px(px(4.))
                .py(px(2.))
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
                .when(!current, |crumb| {
                    crumb
                        .cursor_pointer()
                        .hover(|crumb| crumb.bg(theme::row_hover()))
                        .on_click(move |_, window, cx| run(SharedCommand::Crumb(index), window, cx))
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
        .on_click(move |_, window, cx| run(SharedCommand::Sort(field), window, cx))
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

#[derive(Clone, Copy)]
pub enum SelectedArchiveView {
    Preparing,
    Ready { files: usize, bytes: u64 },
    ChoosingDestination,
}

/// Only a current explicit selection can confirm this immutable observed plan.
/// No file bytes or destination selection until the caller accepts it.
pub fn render_selected_archive(
    request: u64,
    demo: bool,
    names: &[&str],
    state: SelectedArchiveView,
    run: &SharedRun,
) -> AnyElement {
    let cancel = run.clone();
    let confirm = run.clone();
    let ready = matches!(state, SelectedArchiveView::Ready { .. });
    let count = names.len().to_string();
    let detail = match state {
        SelectedArchiveView::Preparing => tr("shared_tab.selected_archive_preparing"),
        SelectedArchiveView::ChoosingDestination => tr("shared_tab.selected_archive_choosing"),
        SelectedArchiveView::Ready { files, bytes } => tr_with(
            "shared_tab.selected_archive_observed",
            &[
                ("count", &count),
                ("files", &files.to_string()),
                ("size", &app_base::format::file_size_label(bytes)),
            ],
        ),
    };
    v_flex()
        .id("selected-archive-panel")
        .size_full()
        .p(px(SIDE_PADDING))
        .gap(px(10.))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("shared_tab.selected_archive_download")),
                )
                .when(demo, |row| row.child(tr("title_bar.demo")))
                .child(
                    Button::new("selected-archive-cancel")
                        .ghost()
                        .compact()
                        .label(tr("common.cancel"))
                        .tab_stop(true)
                        .on_click(move |_, window, cx| {
                            cancel(SharedCommand::CancelSelectedArchive(request), window, cx)
                        }),
                ),
        )
        .child(div().text_size(theme::text_label()).child(detail))
        .child(
            div()
                .text_color(theme::text_muted())
                .text_size(theme::text_small())
                .child(tr("shared_tab.selected_archive_limits")),
        )
        .child(
            v_flex()
                .id("selected-archive-roots")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .gap(px(4.))
                .children(
                    names
                        .iter()
                        .map(|name| div().truncate().child((*name).to_owned())),
                ),
        )
        .child(
            Button::new("selected-archive-confirm")
                .label(tr("shared_tab.selected_archive_confirm"))
                .disabled(!ready)
                .tab_stop(true)
                .on_click(move |_, window, cx| {
                    confirm(SharedCommand::ConfirmSelectedArchive(request), window, cx)
                }),
        )
        .into_any_element()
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
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr("shared_tab.access_overview")),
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
        AccessOverviewView::Loading => div()
            .text_color(theme::text_muted())
            .child(tr("shared_tab.access_loading"))
            .into_any_element(),
        AccessOverviewView::Failed(message) => div()
            .text_color(theme::text_muted())
            .child(message.to_owned())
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
                        .on_click(move |_, window, cx| {
                            run(SharedCommand::AccessTab(value), window, cx)
                        })
                }),
            );
            let query = query.trim().to_lowercase();
            let matches = |row: &AccessDisplayRow| access_row_matches(row, &query);
            let visible = rows
                .iter()
                .filter(|row| row.tab == Some(tab) && matches(row))
                .collect::<Vec<_>>();
            // Unclassified records stay visible in People as a separate section,
            // not in its count. A missing grant is not evidence of no access.
            let unknown = rows
                .iter()
                .filter(|row| row.tab.is_none() && matches(row))
                .collect::<Vec<_>>();
            let row_view = |row: &AccessDisplayRow| {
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
                .child(Input::new(search))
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
                                list.child(div().text_color(theme::text_muted()).child(tr(
                                    if rows.is_empty() {
                                        "shared_tab.access_empty"
                                    } else {
                                        "shared_tab.access_no_match"
                                    },
                                )))
                            },
                        )
                        .children(visible.into_iter().map(row_view))
                        .when(tab == AccessTab::People && !unknown.is_empty(), |list| {
                            list.child(
                                div()
                                    .pt(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tr("common.unknown")),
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
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(entry.name.clone()),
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
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr("shared_tab.access_disclaimer")),
                )
                .children(actions.notice.map(|notice| {
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(notice.to_owned())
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
    run: &SharedRun,
) -> impl IntoElement {
    let folder = entry.is_folder();
    let folder_color = folder.then_some(entry.folder_color);
    let select = run.clone();
    let (open_run, menu_run, more_run) = (run.clone(), run.clone(), run.clone());
    let name = h_flex()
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
                        .tab_stop(true)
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
    v_flex().w_full().children((0..SKELETON_ROWS).map(|index| {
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
    }))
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

fn centered_note(text: String) -> Div {
    centered().child(div().min_w_0().child(text))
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
                .child(Input::new(input).appearance(false).bordered(false)),
        )
        .child(
            div()
                .text_size(theme::text_caption())
                .text_color(theme::text_faint())
                .child(tr(if renaming {
                    "shared_tab.rename_hint"
                } else {
                    "shared_tab.create_hint"
                })),
        )
}

fn search_control(
    input: Option<&Entity<InputState>>,
    scope: SharedScope,
    run: &SharedRun,
) -> AnyElement {
    let label = tr(match scope {
        SharedScope::Library => "shared_tab.filter_folder",
        SharedScope::Messages => "shared_tab.filter_loaded",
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
                    .child(Input::new(input).appearance(false).bordered(false)),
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
    let visible = visible_library_indices(entries, view.query, view.sort);
    let files = visible
        .iter()
        .filter(|&&index| !entries[index].is_folder())
        .count();
    let selected_files = visible
        .iter()
        .filter(|&&index| view.selected.contains(&index) && !entries[index].is_folder())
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
                        .label(tr("shared_tab.selected_archive_download"))
                        .tooltip(if view.can_download_selected_archive {
                            tr("shared_tab.selected_archive_hint")
                        } else {
                            tr("shared_tab.selected_archive_unavailable")
                        })
                        .disabled(!view.can_download_selected_archive)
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
                    div()
                        .text_color(theme::red_soft())
                        .child(tr_with("shared_tab.load_failed", &[("reason", &reason)])),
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
            centered_note(tr("shared_tab.empty_library")).into_any_element()
        }
        Listing::Ready(_) if visible.is_empty() => {
            centered_note(tr("sidebar.filter.no_matches")).into_any_element()
        }
        Listing::Ready(entries) => v_flex()
            .id("library-rows")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(visible.into_iter().map(|index| {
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
                                && entry.parent_item_id.as_deref() == Some(parent.item_id.as_str())
                                && entry.id != parent.item_id
                        }),
                    run,
                )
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
            div()
                .px(px(SIDE_PADDING))
                .pb(px(6.))
                .text_size(theme::text_small())
                .text_color(theme::accent_text())
                .child(status.to_owned())
        }))
        .child(column_header(
            files,
            selected_files,
            view.selected_archive_available,
            view.generation,
            view.sort,
            run,
        ))
        .child(body)
        .into_any_element()
}

pub(super) fn filter_chip(id: impl Into<ElementId>, label: String, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(12.))
        .py(px(4.))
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
    filter_chip(id, label, active).on_click(move |_, window, cx| run(command, window, cx))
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
    can_copy: bool,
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
    let popup = if can_copy {
        popup.item(item(
            tr("common.copy_link"),
            IconName::Link,
            MessageItemAction::CopyLink,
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
    run: &SharedRun,
) -> AnyElement {
    let (open_run, post_run) = (run.clone(), run.clone());
    let open = generation.map_or(SharedCommand::OpenItem(index), |generation| {
        SharedCommand::MessageItem(index, generation, MessageItemAction::Open)
    });
    let jump = generation.map_or(SharedCommand::JumpToPost(index), |generation| {
        SharedCommand::MessageItem(index, generation, MessageItemAction::JumpToPost)
    });
    let (menu_run, more_run) = (run.clone(), run.clone());
    let can_copy = item.copy_url().is_some();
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
        .child(format!("{} in", item.author))
        .child(
            div()
                .id(ElementId::NamedInteger("shared-post".into(), index as u64))
                .truncate()
                .cursor_pointer()
                .hover(|post| post.text_color(theme::accent_text()))
                .on_click(move |_, window, cx| {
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
                        .tab_stop(true)
                        .dropdown_menu(move |popup, _, _| {
                            message_row_menu(popup, index, generation, can_copy, &more_run)
                        }),
                ),
        )
        .context_menu(move |popup, _, _| {
            message_row_menu(popup, index, generation, can_copy, &menu_run)
        })
        .into_any_element()
    } else {
        row.into_any_element()
    }
}

pub fn render_messages(view: MessagesView, run: &SharedRun) -> AnyElement {
    let now = Local::now();
    let groups = grouped_items(
        view.items,
        view.filter,
        view.query,
        now.date_naive(),
        now.offset().fix(),
    );
    let body = if groups.is_empty() {
        centered_note(tr(if view.query.trim().is_empty() {
            "shared_tab.empty_messages"
        } else {
            "sidebar.filter.no_matches"
        }))
        .into_any_element()
    } else {
        v_flex()
            .id("shared-messages")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(groups.into_iter().map(|(group, indices)| {
                v_flex()
                    .w_full()
                    .child(
                        div()
                            .px(px(SIDE_PADDING))
                            .pt(px(12.))
                            .pb(px(4.))
                            .text_size(theme::text_caption())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_faint())
                            .child(group.label()),
                    )
                    .children(indices.into_iter().map(|index| {
                        let download = view
                            .download_states
                            .get(index)
                            .and_then(|state| download_label(state.as_ref()));
                        item_row(
                            index,
                            &view.items[index],
                            download,
                            Some(view.generation),
                            run,
                        )
                    }))
            }))
            .into_any_element()
    };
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
                .child(search_control(view.search, SharedScope::Messages, run)),
        )
        .child(body)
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
        AccessOverviewView, FOLDER_COLORS, ROW_HEIGHT, SIDE_PADDING, SharedCommand, SharedRun,
        entry_row, folder_badge_ink, relative_luminance, render_access_overview,
        sharepoint_folder_color,
    };
    use crate::theme::Shade;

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

    struct SelectedArchivePanelHarness {
        commands: Rc<RefCell<Vec<SharedCommand>>>,
        ready: bool,
    }

    impl Render for SelectedArchivePanelHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let commands = self.commands.clone();
            let run: SharedRun = Rc::new(move |command, _, _| commands.borrow_mut().push(command));
            let view = if self.ready {
                super::SelectedArchiveView::Ready {
                    files: 3,
                    bytes: 1024,
                }
            } else {
                super::SelectedArchiveView::Preparing
            };
            div()
                .size_full()
                .tab_group()
                .child(super::render_selected_archive(
                    17,
                    true,
                    &["Folder", "File"],
                    view,
                    &run,
                ))
        }
    }

    fn selected_archive_panel_keyboard(
        cx: &mut TestAppContext,
        ready: bool,
        expected: SharedCommand,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let commands = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let commands = commands.clone();
            move |_, _| SelectedArchivePanelHarness { commands, ready }
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            if ready {
                window.focus_next(cx);
            }
            assert!(window.focused(cx).is_some());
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
        assert_eq!(&*commands.borrow(), &[expected]);
    }

    #[gpui_kit::test]
    fn selected_archive_preparing_panel_cancel_is_keyboard_reachable(cx: &mut TestAppContext) {
        selected_archive_panel_keyboard(cx, false, SharedCommand::CancelSelectedArchive(17));
    }

    #[gpui_kit::test]
    fn selected_archive_ready_panel_explicit_confirm_is_keyboard_reachable(
        cx: &mut TestAppContext,
    ) {
        selected_archive_panel_keyboard(cx, true, SharedCommand::ConfirmSelectedArchive(17));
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

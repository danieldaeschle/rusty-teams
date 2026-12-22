use std::collections::BTreeSet;
use std::rc::Rc;

use chrono::{Local, Offset as _};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{DriveEntry, LibraryTransfer, QuickSite};

use super::drive_entry::{BADGE_SIZE, entry_badge, modified_text};
use super::file_badge::file_badge;
use super::widgets::{icon, menu_icon};
use crate::channel_files::{
    LibraryPath, MessageFilter, SharedContent, SharedItem, grouped_items, size_label,
};
use crate::downloads::{DownloadState, percent_label};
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
pub enum SharedCommand {
    Scope(SharedScope),
    Filter(MessageFilter),
    Crumb(usize),
    Open(usize),
    OpenInBrowser(usize),
    Download(usize),
    CopyLink(usize),
    SelectFile(usize, bool),
    SelectAllFiles(bool),
    CopySelectedLinks,
    Rename(usize, u64),
    Delete(usize, u64),
    DeleteSelected(u64),
    Transfer(usize, u64, LibraryTransfer),
    TransferSelected(u64, LibraryTransfer),
    DestinationFolder(usize, u64),
    DestinationCrumb(usize, u64),
    DestinationChannel(u64),
    DestinationSite(usize, u64),
    DestinationOneDrive(u64),
    ConfirmTransfer(u64),
    CancelTransfer,
    DownloadTree(usize, u64),
    DownloadSelected(u64),
    ConfirmDelete,
    CancelDelete,
    SubmitName,
    CancelName,
    ReplaceUpload,
    CreateMissingUpload,
    KeepBothUpload,
    CancelUpload,
    Retry,
    ToggleNewFolder,
    Upload(u64),
    UploadFolder(u64),
    OpenSharePoint,
    OpenItem(usize),
    JumpToPost(usize),
}

pub type SharedRun = Rc<dyn Fn(SharedCommand, &mut Window, &mut App)>;

pub enum Listing {
    Loading,
    Failed(String),
    Ready(Vec<DriveEntry>),
}

pub struct DestinationView<'a> {
    pub action: LibraryTransfer,
    pub path: &'a LibraryPath,
    pub folders: &'a [DriveEntry],
    pub sites: &'a [QuickSite],
    pub revision: u64,
    pub count: usize,
    pub loading: bool,
    pub failed: bool,
    pub can_confirm: bool,
    pub allow_sites: bool,
}

pub struct LibraryView<'a> {
    pub destination: Option<DestinationView<'a>>,
    pub path: Option<&'a LibraryPath>,
    pub listing: &'a Listing,
    pub selected: &'a BTreeSet<usize>,
    pub new_folder: Option<&'a Entity<InputState>>,
    pub renaming: bool,
    pub delete_confirmation: Option<&'a str>,
    pub conflict: Option<(&'a str, bool)>,
    pub missing: Option<&'a str>,
    pub progress: Option<u8>,
    pub writable: bool,
    pub busy: bool,
    pub generation: u64,
    pub status: Option<&'a str>,
    pub download_states: Vec<Option<DownloadState>>,
}

pub struct MessagesView<'a> {
    pub items: &'a [SharedItem],
    pub filter: MessageFilter,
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
        .text_size(px(12.5))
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

fn upload_menu(generation: u64, run: &SharedRun) -> impl IntoElement {
    let run = run.clone();
    Button::new("library-upload")
        .ghost()
        .compact()
        .icon(IconName::Upload)
        .label(tr("common.upload"))
        .dropdown_menu(move |menu, _, _| {
            let files = run.clone();
            let folder = run.clone();
            menu.item(
                PopupMenuItem::new(tr("shared_tab.upload_files"))
                    .icon(menu_icon(IconName::Upload))
                    .on_click(move |_, window, cx| {
                        files(SharedCommand::Upload(generation), window, cx)
                    }),
            )
            .item(
                PopupMenuItem::new(tr("shared_tab.upload_folder"))
                    .icon(menu_icon(IconName::Folder))
                    .on_click(move |_, window, cx| {
                        folder(SharedCommand::UploadFolder(generation), window, cx)
                    }),
            )
        })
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
                .text_size(px(13.))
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

fn column_header(files: usize, selected: usize, run: &SharedRun) -> Div {
    let run = run.clone();
    h_flex()
        .w_full()
        .flex_none()
        .h(px(28.))
        .px(px(SIDE_PADDING))
        .gap(px(12.))
        .items_center()
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_faint())
        .child(
            Checkbox::new("library-select-all")
                .accessibility_label(tr("app_menu.select_all"))
                .checked(files > 0 && selected == files)
                .disabled(files == 0)
                .on_change(move |checked, window, cx| {
                    run(SharedCommand::SelectAllFiles(*checked), window, cx)
                }),
        )
        .child(
            column(None)
                .pl(px(BADGE_SIZE + 8.))
                .child(tr("shared_tab.name")),
        )
        .child(column(Some(MODIFIED_WIDTH)).child(tr("shared_tab.modified")))
        .child(column(Some(MODIFIED_BY_WIDTH)).child(tr("shared_tab.modified_by")))
        .child(column(Some(SIZE_WIDTH)).child(tr("shared_tab.size")))
}

fn entry_row(
    index: usize,
    entry: &DriveEntry,
    selected: bool,
    download: Option<String>,
    writable: bool,
    generation: u64,
    run: &SharedRun,
) -> impl IntoElement {
    let folder = entry.is_folder();
    let select = run.clone();
    let (open_run, menu_run) = (run.clone(), run.clone());
    let name = h_flex()
        .flex_1()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .child(entry_badge(entry))
        .child(
            div()
                .truncate()
                .text_size(px(13.))
                .text_color(theme::text())
                .child(entry.name.clone()),
        )
        .children(download.map(|label| {
            div()
                .flex_none()
                .text_size(px(11.5))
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
        .text_size(px(12.5))
        .text_color(theme::text_muted())
        .when(selected, |row| row.bg(theme::selection()))
        .hover(|row| row.bg(theme::row_hover()))
        .on_click(move |_, window, cx| open_run(SharedCommand::Open(index), window, cx))
        .child(
            div().w_4().flex_none().child(
                Checkbox::new(("library-check", index))
                    .accessibility_label(entry.name.clone())
                    .checked(selected)
                    .on_change(move |checked, window, cx| {
                        cx.stop_propagation();
                        select(SharedCommand::SelectFile(index, *checked), window, cx);
                    }),
            ),
        )
        .child(name)
        .child(column(Some(MODIFIED_WIDTH)).child(modified_text(entry)))
        .child(column(Some(MODIFIED_BY_WIDTH)).child(entry.modified_by.clone().unwrap_or_default()))
        .child(column(Some(SIZE_WIDTH)).child(size_label(entry)))
        .context_menu(move |popup, _, _| {
            let item = |label: String, glyph: IconName, command: SharedCommand| {
                let run = menu_run.clone();
                PopupMenuItem::new(label)
                    .icon(menu_icon(glyph))
                    .on_click(move |_, window, cx| run(command, window, cx))
            };
            let popup = popup.item(item(
                tr("text_viewer.open_in_browser"),
                IconName::ExternalLink,
                SharedCommand::OpenInBrowser(index),
            ));
            let popup = if folder {
                popup.item(item(
                    tr("text_viewer.download"),
                    IconName::Download,
                    SharedCommand::DownloadTree(index, generation),
                ))
            } else {
                popup.item(item(
                    tr("text_viewer.download"),
                    IconName::Download,
                    SharedCommand::Download(index),
                ))
            };
            let popup = popup.item(item(
                tr("common.copy_link"),
                IconName::Link,
                SharedCommand::CopyLink(index),
            ));
            if !writable {
                return popup;
            }
            let popup = popup
                .item(item(
                    tr("shared_tab.move_to"),
                    IconName::Folder,
                    SharedCommand::Transfer(index, generation, LibraryTransfer::Move),
                ))
                .item(item(
                    tr("shared_tab.copy_to"),
                    IconName::Folder,
                    SharedCommand::Transfer(index, generation, LibraryTransfer::Copy),
                ));
            let rename = menu_run.clone();
            let delete = menu_run.clone();
            popup
                .item(
                    PopupMenuItem::new(tr("shared_tab.rename")).on_click(move |_, window, cx| {
                        rename(SharedCommand::Rename(index, generation), window, cx)
                    }),
                )
                .item(
                    PopupMenuItem::new(tr("common.delete")).on_click(move |_, window, cx| {
                        delete(SharedCommand::Delete(index, generation), window, cx)
                    }),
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
        .text_size(px(13.))
        .text_color(theme::text_muted())
}

fn centered_note(text: String) -> Div {
    centered().child(text)
}

fn new_folder_row(input: &Entity<InputState>, renaming: bool, run: &SharedRun) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .pb(px(8.))
        .gap(px(8.))
        .items_center()
        .child(icon(IconName::Folder, 18., theme::accent_text()))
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
        .child(action_button(
            "library-submit-name",
            if renaming {
                tr("shared_tab.rename")
            } else {
                tr("common.create")
            },
            SharedCommand::SubmitName,
            run,
        ))
        .child(action_button(
            "library-cancel-name",
            tr("common.cancel"),
            SharedCommand::CancelName,
            run,
        ))
}

fn action_button(
    id: &'static str,
    label: String,
    command: SharedCommand,
    run: &SharedRun,
) -> Button {
    let run = run.clone();
    Button::new(id)
        .ghost()
        .compact()
        .label(label)
        .on_click(move |_, window, cx| run(command, window, cx))
}

fn confirmation_row(text: &str, actions: Vec<Button>) -> Div {
    v_flex()
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .py(px(8.))
        .gap(px(6.))
        .child(div().text_size(px(13.)).child(text.to_owned()))
        .child(h_flex().gap(px(8.)).children(actions))
}

fn render_destination(view: DestinationView<'_>, run: &SharedRun) -> AnyElement {
    let action = if view.action == LibraryTransfer::Move {
        tr("shared_tab.move_to")
    } else {
        tr("shared_tab.copy_to")
    };
    let here = if view.action == LibraryTransfer::Move {
        tr("shared_tab.move_here")
    } else {
        tr("shared_tab.copy_here")
    };
    let mut trail = h_flex()
        .tab_group()
        .gap(px(5.))
        .items_center()
        .min_w_0()
        .w_full()
        .flex_none();
    for (index, crumb) in view.path.crumbs().iter().enumerate() {
        let label = crumb.name.clone();
        let run = run.clone();
        let revision = view.revision;
        if index > 0 {
            trail = trail.child(icon(IconName::ChevronRight, 12., theme::text_muted()));
        }
        trail = trail.child(
            div()
                .id(ElementId::NamedInteger(
                    "destination-crumb".into(),
                    index as u64,
                ))
                .tab_index(index as isize)
                .border_1()
                .border_color(theme::accent().opacity(0.))
                .focus_visible(|row| row.border_color(theme::accent()))
                .truncate()
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    run(SharedCommand::DestinationCrumb(index, revision), window, cx)
                })
                .child(label),
        );
    }
    let body = if view.loading {
        centered_note(tr("shared_tab.destination_loading")).into_any_element()
    } else if view.failed {
        centered_note(tr("shared_tab.change_failed")).into_any_element()
    } else if view.folders.is_empty() {
        centered_note(tr("shared_tab.destination_empty")).into_any_element()
    } else {
        v_flex()
            .id("destination-folders")
            .tab_group()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(view.folders.iter().enumerate().map(|(index, folder)| {
                let run = run.clone();
                let revision = view.revision;
                h_flex()
                    .id(ElementId::NamedInteger(
                        "destination-folder".into(),
                        index as u64,
                    ))
                    .tab_index(index as isize)
                    .border_1()
                    .border_color(theme::accent().opacity(0.))
                    .focus_visible(|row| row.border_color(theme::accent()))
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .flex_none()
                    .px(px(12.))
                    .gap(px(8.))
                    .items_center()
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::row_hover()))
                    .on_click(move |_, window, cx| {
                        run(
                            SharedCommand::DestinationFolder(index, revision),
                            window,
                            cx,
                        )
                    })
                    .child(entry_badge(folder))
                    .child(div().truncate().child(folder.name.clone()))
            }))
            .into_any_element()
    };
    v_flex()
        .size_full()
        .p(px(SIDE_PADDING))
        .gap(px(10.))
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{action} ({})", view.count)),
                )
                .child(action_button(
                    "destination-cancel",
                    tr("common.cancel"),
                    SharedCommand::CancelTransfer,
                    run,
                ))
                .child(
                    action_button(
                        "destination-confirm",
                        here,
                        SharedCommand::ConfirmTransfer(view.revision),
                        run,
                    )
                    .disabled(!view.can_confirm),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .items_center()
                .child(action_button(
                    "destination-channel",
                    tr("shared_tab.destination_channel"),
                    SharedCommand::DestinationChannel(view.revision),
                    run,
                ))
                .when(view.allow_sites, |row| {
                    row.child(action_button(
                        "destination-onedrive",
                        tr("shared_tab.destination_onedrive"),
                        SharedCommand::DestinationOneDrive(view.revision),
                        run,
                    ))
                }),
        )
        .when(!view.sites.is_empty(), |pane| {
            pane.child(
                v_flex()
                    .id("destination-sites")
                    .tab_group()
                    .max_h(px(100.))
                    .overflow_y_scrollbar()
                    .children(view.sites.iter().enumerate().map(|(index, site)| {
                        let run = run.clone();
                        let revision = view.revision;
                        div()
                            .id(ElementId::NamedInteger(
                                "destination-site".into(),
                                index as u64,
                            ))
                            .tab_index(index as isize)
                            .border_1()
                            .border_color(theme::accent().opacity(0.))
                            .focus_visible(|row| row.border_color(theme::accent()))
                            .px(px(8.))
                            .py(px(4.))
                            .cursor_pointer()
                            .hover(|row| row.bg(theme::row_hover()))
                            .child(site.name.clone())
                            .on_click(move |_, window, cx| {
                                run(SharedCommand::DestinationSite(index, revision), window, cx)
                            })
                    })),
            )
        })
        .child(trail)
        .child(body)
        .into_any_element()
}

pub fn render_library(mut view: LibraryView, run: &SharedRun) -> AnyElement {
    if let Some(destination) = view.destination.take() {
        return render_destination(destination, run);
    }
    let entries = match view.listing {
        Listing::Ready(entries) => entries.as_slice(),
        _ => &[],
    };
    let files = entries.len();
    let toolbar = view.path.map(|path| {
        if !view.selected.is_empty() {
            let copy = run.clone();
            let can_copy = view.selected.iter().all(|&index| {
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
                            copy(SharedCommand::CopySelectedLinks, window, cx)
                        }),
                )
                .when(!view.busy, |toolbar| {
                    toolbar.child(action_button(
                        "library-download-selected",
                        tr("text_viewer.download"),
                        SharedCommand::DownloadSelected(view.generation),
                        run,
                    ))
                })
                .when(view.writable && !view.busy, |toolbar| {
                    toolbar
                        .when(view.selected.len() == 1, |toolbar| {
                            let index = *view.selected.first().expect("one selected entry");
                            toolbar.child(
                                action_button(
                                    "library-rename-selected",
                                    tr("shared_tab.rename"),
                                    SharedCommand::Rename(index, view.generation),
                                    run,
                                )
                                .disabled(entries.get(index).is_none()),
                            )
                        })
                        .child(action_button(
                            "library-move-selected",
                            tr("shared_tab.move_to"),
                            SharedCommand::TransferSelected(view.generation, LibraryTransfer::Move),
                            run,
                        ))
                        .child(action_button(
                            "library-copy-selected",
                            tr("shared_tab.copy_to"),
                            SharedCommand::TransferSelected(view.generation, LibraryTransfer::Copy),
                            run,
                        ))
                        .child(action_button(
                            "library-delete-selected",
                            tr("common.delete"),
                            SharedCommand::DeleteSelected(view.generation),
                            run,
                        ))
                })
                .child(tool_button(
                    "library-clear",
                    tr("common.cancel"),
                    IconName::X,
                    SharedCommand::SelectAllFiles(false),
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
            .when(view.writable && !view.busy, |toolbar| {
                toolbar
                    .child(tool_button(
                        "library-new-folder",
                        tr("shared_tab.new_folder"),
                        IconName::Plus,
                        SharedCommand::ToggleNewFolder,
                        run,
                    ))
                    .child(upload_menu(view.generation, run))
            })
            .child(
                action_button(
                    "library-refresh",
                    tr("shared_tab.refresh"),
                    SharedCommand::Retry,
                    run,
                )
                .disabled(view.busy),
            )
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
        Listing::Ready(entries) => v_flex()
            .id("library-rows")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(entries.iter().enumerate().map(|(index, entry)| {
                let download = view
                    .download_states
                    .get(index)
                    .and_then(|state| download_label(state.as_ref()));
                entry_row(
                    index,
                    entry,
                    view.selected.contains(&index),
                    download,
                    view.writable && !view.busy,
                    view.generation,
                    run,
                )
            }))
            .into_any_element(),
    };
    v_flex()
        .size_full()
        .child(header(SharedScope::Library, true, None, run))
        .children(toolbar.map(|toolbar| {
            h_flex()
                .w_full()
                .flex_none()
                .px(px(SIDE_PADDING))
                .pb(px(6.))
                .child(toolbar)
        }))
        .children(
            view.new_folder
                .map(|input| new_folder_row(input, view.renaming, run)),
        )
        .children(view.delete_confirmation.map(|text| {
            confirmation_row(
                text,
                vec![
                    action_button(
                        "library-cancel-delete",
                        tr("common.cancel"),
                        SharedCommand::CancelDelete,
                        run,
                    ),
                    action_button(
                        "library-confirm-delete",
                        tr("common.delete"),
                        SharedCommand::ConfirmDelete,
                        run,
                    )
                    .danger(),
                ],
            )
        }))
        .children(view.conflict.map(|(name, replace)| {
            let text = tr_with("shared_tab.upload_conflict", &[("name", name)]);
            let mut actions = Vec::new();
            if replace {
                actions.push(
                    action_button(
                        "library-replace",
                        tr("shared_tab.replace"),
                        SharedCommand::ReplaceUpload,
                        run,
                    )
                    .danger(),
                );
            }
            actions.push(action_button(
                "library-keep-both",
                tr("shared_tab.keep_both"),
                SharedCommand::KeepBothUpload,
                run,
            ));
            actions.push(action_button(
                "library-cancel-upload",
                tr("common.cancel"),
                SharedCommand::CancelUpload,
                run,
            ));
            confirmation_row(&text, actions)
        }))
        .children(view.missing.map(|name| {
            confirmation_row(
                &tr_with("shared_tab.upload_missing", &[("name", name)]),
                vec![
                    action_button(
                        "library-upload-missing-cancel",
                        tr("common.cancel"),
                        SharedCommand::CancelUpload,
                        run,
                    ),
                    action_button(
                        "library-upload-missing-create",
                        tr("common.upload"),
                        SharedCommand::CreateMissingUpload,
                        run,
                    ),
                ],
            )
        }))
        .children(view.progress.map(|percent| {
            div()
                .mx(px(SIDE_PADDING))
                .h(px(4.))
                .rounded_full()
                .bg(theme::surface_raised())
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .w(relative(f32::from(percent) / 100.))
                        .bg(theme::accent()),
                )
        }))
        .children(view.status.map(|status| {
            div()
                .px(px(SIDE_PADDING))
                .pb(px(6.))
                .text_size(px(12.))
                .text_color(theme::accent_text())
                .child(status.to_owned())
        }))
        .child(column_header(files, view.selected.len(), run))
        .child(body)
        .into_any_element()
}

fn chip(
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
        .rounded_full()
        .cursor_pointer()
        .text_size(px(12.))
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
        .on_click(move |_, window, cx| run(command, window, cx))
        .child(label)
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

pub fn item_row(
    index: usize,
    item: &SharedItem,
    download: Option<String>,
    run: &SharedRun,
) -> Stateful<Div> {
    let (open_run, post_run) = (run.clone(), run.clone());
    // A file sent without text has no excerpt, so the jump link needs a label of its own.
    let post = if item.post_label.is_empty() {
        tr("state.reply_excerpt.message")
    } else {
        format!("\u{201c}{}\u{201d}", item.post_label)
    };
    let source = h_flex()
        .gap(px(4.))
        .text_size(px(12.))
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
                    post_run(SharedCommand::JumpToPost(index), window, cx)
                })
                .child(post),
        );
    h_flex()
        .id(ElementId::NamedInteger("shared-item".into(), index as u64))
        .w_full()
        .flex_none()
        .px(px(SIDE_PADDING))
        .py(px(6.))
        .gap(px(8.))
        .items_center()
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .on_click(move |_, window, cx| open_run(SharedCommand::OpenItem(index), window, cx))
        .child(item_badge(item))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(theme::text())
                        .child(item.name().to_owned()),
                )
                .child(source),
        )
        .children(download.map(|label| {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme::accent_text())
                .child(label)
        }))
}

pub fn render_messages(view: MessagesView, run: &SharedRun) -> AnyElement {
    let now = Local::now();
    let groups = grouped_items(
        view.items,
        view.filter,
        now.date_naive(),
        now.offset().fix(),
    );
    let body = if groups.is_empty() {
        centered_note(tr("shared_tab.empty_messages")).into_any_element()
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
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_faint())
                            .child(group.label()),
                    )
                    .children(indices.into_iter().map(|index| {
                        let download = view
                            .download_states
                            .get(index)
                            .and_then(|state| download_label(state.as_ref()));
                        item_row(index, &view.items[index], download, run)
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
        .child(body)
        .into_any_element()
}

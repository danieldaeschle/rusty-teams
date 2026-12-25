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
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::DriveEntry;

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
    Rename(usize, u64),
    Delete(usize, u64),
    ConfirmDelete(u64),
    CancelDelete(u64),
    SelectFile(usize, bool),
    SelectAllFiles(bool),
    CopySelectedLinks,
    Retry,
    ToggleNewFolder,
    Upload,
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

pub struct LibraryView<'a> {
    pub path: Option<&'a LibraryPath>,
    pub listing: &'a Listing,
    pub selected: &'a BTreeSet<usize>,
    pub new_folder: Option<&'a Entity<InputState>>,
    pub renaming: bool,
    pub delete_confirmation: Option<&'a str>,
    pub writable: bool,
    pub can_write: bool,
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

fn column_header(files: usize, selected: usize, run: &SharedRun) -> Div {
    let run = run.clone();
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

fn library_row_menu(
    popup: PopupMenu,
    folder: bool,
    index: usize,
    mutation_generation: Option<u64>,
    run: &SharedRun,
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
        SharedCommand::OpenInBrowser(index),
    ));
    let popup = if folder {
        popup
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
    if let Some(generation) = mutation_generation {
        popup
            .item(item(
                tr("shared_tab.rename"),
                IconName::Pencil,
                SharedCommand::Rename(index, generation),
            ))
            .item(item(
                tr("common.delete"),
                IconName::Trash,
                SharedCommand::Delete(index, generation),
            ))
    } else {
        popup
    }
}

fn entry_row(
    index: usize,
    entry: &DriveEntry,
    selected: bool,
    download: Option<String>,
    mutation_generation: Option<u64>,
    run: &SharedRun,
) -> impl IntoElement {
    let folder = entry.is_folder();
    let select = run.clone();
    let (open_run, menu_run, more_run) = (run.clone(), run.clone(), run.clone());
    let name = h_flex()
        .flex_1()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .child(entry_badge(entry))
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
        .on_click(move |_, window, cx| open_run(SharedCommand::Open(index), window, cx))
        .child(div().w_4().flex_none().when(!folder, |cell| {
            cell.child(
                Checkbox::new(("library-check", index))
                    .accessibility_label(entry.name.clone())
                    .checked(selected)
                    .on_change(move |checked, window, cx| {
                        cx.stop_propagation();
                        select(SharedCommand::SelectFile(index, *checked), window, cx);
                    }),
            )
        }))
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
                        .dropdown_menu(move |popup, _, _| {
                            library_row_menu(popup, folder, index, mutation_generation, &more_run)
                        }),
                ),
        )
        .child(column(Some(MODIFIED_WIDTH)).child(modified_text(entry)))
        .child(column(Some(MODIFIED_BY_WIDTH)).child(entry.modified_by.clone().unwrap_or_default()))
        .child(column(Some(SIZE_WIDTH)).child(size_label(entry)))
        .context_menu(move |popup, _, _| {
            library_row_menu(popup, folder, index, mutation_generation, &menu_run)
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

pub fn render_library(view: LibraryView, run: &SharedRun) -> AnyElement {
    let entries = match view.listing {
        Listing::Ready(entries) => entries.as_slice(),
        _ => &[],
    };
    let files = entries.iter().filter(|entry| !entry.is_folder()).count();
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
            .when(view.can_write, |bar| {
                bar.child(tool_button(
                    "library-new-folder",
                    tr("shared_tab.new_folder"),
                    IconName::Plus,
                    SharedCommand::ToggleNewFolder,
                    run,
                ))
            })
            .when(view.can_write, |bar| {
                bar.child(tool_button(
                    "library-upload",
                    tr("common.upload"),
                    IconName::Upload,
                    SharedCommand::Upload,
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
                    generation,
                    run,
                )
            }))
            .into_any_element(),
    };
    v_flex()
        .size_full()
        .child(header(SharedScope::Library, true, toolbar, run))
        .children(
            view.new_folder
                .map(|input| new_folder_row(input, view.renaming)),
        )
        .children(view.delete_confirmation.map(|text| {
            let confirm = run.clone();
            let cancel = run.clone();
            let generation = view.generation;
            v_flex()
                .px(px(SIDE_PADDING))
                .pb(px(8.))
                .gap(px(8.))
                .child(div().text_size(theme::text_label()).child(text.to_owned()))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(
                            Button::new("library-cancel-delete")
                                .label(tr("common.cancel"))
                                .on_click(move |_, window, cx| {
                                    cancel(SharedCommand::CancelDelete(generation), window, cx)
                                }),
                        )
                        .child(
                            Button::new("library-confirm-delete")
                                .danger()
                                .label(tr("common.delete"))
                                .disabled(!view.writable)
                                .on_click(move |_, window, cx| {
                                    confirm(SharedCommand::ConfirmDelete(generation), window, cx)
                                }),
                        ),
                )
        }))
        .children(view.status.map(|status| {
            div()
                .px(px(SIDE_PADDING))
                .pb(px(6.))
                .text_size(theme::text_small())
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

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div,
    };
    use teams_core::DriveEntry;

    use super::{SharedCommand, SharedRun, entry_row};

    struct RowHarness {
        entry: DriveEntry,
        commands: Rc<RefCell<Vec<SharedCommand>>>,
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
                Some(42),
                &run,
            ))
        }
    }

    fn keyboard_menu_command(cx: &mut TestAppContext, keys: &str, expected: SharedCommand) {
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

    #[gpui_kit::test]
    fn library_more_actions_rename_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(cx, "down down down enter", SharedCommand::Rename(0, 42));
    }

    #[gpui_kit::test]
    fn library_more_actions_delete_is_keyboard_reachable(cx: &mut TestAppContext) {
        keyboard_menu_command(
            cx,
            "down down down down enter",
            SharedCommand::Delete(0, 42),
        );
    }
}

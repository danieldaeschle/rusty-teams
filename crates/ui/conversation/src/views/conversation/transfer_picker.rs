use std::collections::HashSet;

use app_ui_kit::key_stops::{RING_ROOM, StopScroll};
use app_ui_kit::list_cursor::{ListCursor, ListKey, ListMarks};
use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{DriveEntry, DriveFolder};

use crate::app_state::AppState;
use crate::channel_files::{Crumb, LibraryPath};
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme;
use crate::views::widgets::symbol;

use super::ConversationView;
use super::shared::library_mutation_error;

const DIALOG_WIDTH: f32 = 460.;
const LIST_HEIGHT: f32 = 240.;
/// Three lines and a bit, so it shows that there is more.
const CHANNELS_HEIGHT: f32 = 110.;
const TRANSFER_CURSOR_TAG: &str = "shared/transfer/cursor";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TransferKind {
    Move,
    Copy,
}

impl TransferKind {
    fn title(self, items: &[DriveEntry]) -> String {
        let label = match items {
            [single] => single.name.clone(),
            many => tr_with(
                "shared_tab.transfer_items",
                &[("count", &many.len().to_string())],
            ),
        };
        let key = match self {
            Self::Move => "shared_tab.move_title",
            Self::Copy => "shared_tab.copy_title",
        };
        tr_with(key, &[("name", &label)])
    }

    fn confirm_label(self) -> String {
        match self {
            Self::Move => tr("shared_tab.move_here"),
            Self::Copy => tr("shared_tab.copy_here"),
        }
    }
}

struct TransferPicker {
    kind: TransferKind,
    app: Entity<AppState>,
    view: WeakEntity<ConversationView>,
    source_folder: DriveFolder,
    excluded_folder_ids: HashSet<String>,
    path: LibraryPath,
    folders: Vec<DriveEntry>,
    other_channels: Vec<(String, String)>,
    loading: bool,
    error: Option<String>,
    load_seq: u64,
    scroll: ScrollHandle,
    focus: FocusHandle,
    cursor: ListCursor,
    /// The folder in the list, or the channel that it waits for.
    listed: String,
    channels_scroll: StopScroll,
}

impl TransferPicker {
    fn can_confirm(&self) -> bool {
        if self.loading || self.error.is_some() {
            return false;
        }
        let dest = self.path.current();
        if dest.drive_id.is_empty() || dest.item_id.is_empty() {
            return false;
        }
        if dest.drive_id == self.source_folder.drive_id
            && dest.item_id == self.source_folder.item_id
        {
            return false;
        }
        if self.excluded_folder_ids.contains(&dest.item_id) {
            return false;
        }
        self.kind == TransferKind::Copy || dest.drive_id == self.source_folder.drive_id
    }

    fn cross_library_move_blocked(&self) -> bool {
        self.kind == TransferKind::Move
            && !self.loading
            && self.path.current().drive_id != self.source_folder.drive_id
    }

    fn load_current(&mut self, cx: &mut Context<Self>) {
        self.load_seq += 1;
        let seq = self.load_seq;
        self.cursor.reset();
        let place = self.path.crumbs().last();
        self.listed = place.map_or_else(String::new, |crumb| crumb.name.clone());
        self.scroll.set_offset(Point::default());
        let folder = self.path.current().clone();
        let state = self.app.read(cx);
        if state.mode.demo {
            let entries = self
                .view
                .read_with(cx, |view, _| view.demo_library.children(&folder.item_id))
                .unwrap_or_default();
            self.folders = entries.into_iter().filter(DriveEntry::is_folder).collect();
            self.folders
                .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            self.loading = false;
            self.error = None;
            cx.notify();
            return;
        }
        let Some(engine) = state.engine.clone() else {
            self.loading = false;
            self.error = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        self.folders.clear();
        cx.notify();
        let receiver = runtime::spawn(async move { engine.library_children(&folder).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(entries)) => Ok(entries),
                Ok(Err(error)) => Err(library_mutation_error(&error)),
                Err(_) => Err(tr("shared_tab.change_failed")),
            };
            this.update(cx, |this, cx| {
                if this.load_seq != seq {
                    return;
                }
                this.loading = false;
                match outcome {
                    Ok(entries) => {
                        let mut folders: Vec<DriveEntry> =
                            entries.into_iter().filter(DriveEntry::is_folder).collect();
                        folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                        this.folders = folders;
                    }
                    Err(reason) => {
                        this.error = Some(reason);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_channel(&mut self, channel_id: String, label: String, cx: &mut Context<Self>) {
        self.load_seq += 1;
        let seq = self.load_seq;
        let state = self.app.read(cx);
        if state.mode.demo {
            let root = self
                .view
                .update(cx, |view, _| view.demo_library.root(&channel_id, &label))
                .ok();
            if let Some(root) = root {
                self.path = LibraryPath::new(Crumb {
                    name: label,
                    folder: root.folder(),
                    web_url: root.web_url,
                });
                self.load_current(cx);
            }
            return;
        }
        self.listed = label.clone();
        let Some(engine) = state.engine.clone() else {
            self.error = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        self.folders.clear();
        cx.notify();
        let receiver =
            runtime::spawn(async move { engine.channel_library_root(&channel_id).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(root)) => Ok(root),
                Ok(Err(error)) => Err(library_mutation_error(&error)),
                Err(_) => Err(tr("shared_tab.change_failed")),
            };
            this.update(cx, |this, cx| {
                if this.load_seq != seq {
                    return;
                }
                match outcome {
                    Ok(root) => {
                        this.path = LibraryPath::new(Crumb {
                            name: label,
                            folder: root.folder(),
                            web_url: root.web_url,
                        });
                        this.load_current(cx);
                    }
                    Err(reason) => {
                        this.loading = false;
                        this.error = Some(reason);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

impl TransferPicker {
    fn folder_rows(&self) -> Vec<(SharedString, usize)> {
        let folders = self.folders.iter().enumerate();
        folders
            .map(|(index, folder)| (folder.id.clone().into(), index))
            .collect()
    }

    fn enter_folder(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(folder) = self.folders.get(index).cloned() else {
            return;
        };
        if !self.excluded_folder_ids.contains(&folder.id) {
            self.path.enter(&folder);
            self.load_current(cx);
        }
    }

    fn on_folder_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.folder_rows();
        let Some(key) = self.cursor.key(event, &rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(pressed) = key
            && let Some((_, index)) = rows.iter().find(|(row, _)| *row == pressed)
        {
            self.enter_folder(*index, cx);
        }
    }

    /// What was pressed can go. After a key the keyboard goes on in the folders that come now.
    fn focus_folders(&self, press: &ClickEvent, window: &mut Window, cx: &mut App) {
        if press.is_keyboard() || window.is_a11y_active() {
            self.cursor.focus(window, cx);
        } else if !self.cursor.has_focus(window) {
            window.focus(&self.focus, cx);
        }
    }

    fn crumb_bar(&self, cx: &Context<Self>) -> Div {
        let crumbs = self.path.crumbs();
        let last = crumbs.len() - 1;
        let buttons = crumbs.iter().enumerate().map(|(index, crumb)| {
            let button = Button::new(("transfer-crumb", index))
                .ghost()
                .compact()
                .label(crumb.name.clone())
                .disabled(index == last)
                .on_click(cx.listener(move |this, press, window, cx| {
                    this.focus_folders(press, window, cx);
                    this.path.go_to(index);
                    this.load_current(cx);
                }));
            let slash = (index > 0).then(|| {
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child("/")
            });
            h_flex()
                .items_center()
                .gap(px(2.))
                .children(slash)
                .child(button)
        });
        h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(2.))
            .items_center()
            .children(buttons)
    }

    /// What the list says instead of folders.
    fn folders_note(&self) -> Option<Stateful<Div>> {
        let note = if self.loading {
            read_text("transfer-loading", tr("calendar.view.loading"))
                .text_color(theme::text_muted())
        } else if let Some(error) = &self.error {
            read_news("transfer-problem", error.clone()).text_color(theme::red_soft())
        } else if self.folders.is_empty() {
            read_news("transfer-empty", tr("shared_tab.transfer_empty"))
                .text_color(theme::text_muted())
        } else {
            return None;
        };
        Some(note.p(px(12.)).text_size(theme::text_small()))
    }

    fn folder_row(
        &self,
        index: usize,
        folder: &DriveEntry,
        marks: &ListMarks,
        cx: &Context<Self>,
    ) -> Div {
        let excluded = self.excluded_folder_ids.contains(&folder.id);
        let row = h_flex()
            .id(("transfer-folder", index))
            .button_named(folder.name.clone())
            .when(marks.is_on(&folder.id), |row| row.aria_active_descendant())
            .w_full()
            .gap(px(8.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(6.))
            .text_size(theme::text_label())
            .child(symbol("folder", 18., theme::text_muted()))
            .child(div().min_w_0().truncate().child(folder.name.clone()))
            .map(|row| match excluded {
                true => row.opacity(0.5).on_press_nothing(),
                false => row
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::popup_hover()))
                    .on_press(cx.listener(move |this, press, window, cx| {
                        this.focus_folders(press, window, cx);
                        this.enter_folder(index, cx);
                    })),
            });
        marks.mark(&folder.id, row.into_any_element())
    }

    fn folder_marks(&mut self, rows: &[(SharedString, usize)], window: &Window) -> ListMarks {
        let has_to_scroll = self.cursor.follow_row(rows, window).is_some();
        let marks = self.cursor.marks(rows, window);
        match has_to_scroll {
            true => marks.reveal_in(&self.scroll),
            false => marks,
        }
    }

    fn folder_list(&mut self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let rows = self.folder_rows();
        let marks = self.folder_marks(&rows, window);
        let name = self.listed.clone();
        // Also while they load, so that Tab doesn't go past them.
        let has_rows = self.loading || !rows.is_empty();
        let folders = self.folders.iter().enumerate();
        let content = match self.folders_note() {
            Some(note) => note.into_any_element(),
            None => v_flex()
                .w_full()
                .gap(px(2.))
                .children(folders.map(|(index, folder)| self.folder_row(index, folder, &marks, cx)))
                .into_any_element(),
        };
        marks
            .hold(div(), ("transfer-folders", name), has_rows)
            // Enter opens the folder, and doesn't confirm the dialog.
            .key_context("Button")
            .on_key_down(cx.listener(Self::on_folder_key))
            .w_full()
            .child(content)
    }

    fn channel_list(&self, cx: &Context<Self>) -> Option<Div> {
        if self.other_channels.is_empty() {
            return None;
        }
        let channels = self.other_channels.iter().enumerate();
        let buttons = channels.map(|(index, (id, label))| {
            let (id, name) = (id.clone(), label.clone());
            Button::new(("transfer-channel", index))
                .debug_selector(move || format!("shared/transfer/channel-{index}"))
                .ghost()
                .compact()
                .label(label.clone())
                .on_click(cx.listener(move |this, press, window, cx| {
                    this.focus_folders(press, window, cx);
                    this.open_channel(id.clone(), name.clone(), cx);
                }))
        });
        let buttons = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(4.))
            .p(px(RING_ROOM))
            .children(buttons);
        let title = tr("shared_tab.other_channels");
        Some(
            v_flex()
                .w_full()
                .gap(px(4.))
                .pt(px(6.))
                .child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(title.clone()),
                )
                .child(
                    div()
                        .id("transfer-channels")
                        .debug_selector(|| "shared/transfer/channels".into())
                        .group_named(title)
                        .w_full()
                        .max_h(px(CHANNELS_HEIGHT))
                        .overflow_y_scroll()
                        .track_scroll(&self.channels_scroll.handle)
                        .child(self.channels_scroll.content(buttons)),
                ),
        )
    }

    fn blocked_note(&self) -> Option<Stateful<Div>> {
        self.cross_library_move_blocked().then(|| {
            read_news("transfer-blocked", tr("shared_tab.move_same_library"))
                .text_size(theme::text_small())
                .text_color(theme::red_soft())
        })
    }
}

impl Render for TransferPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let folders = self.folder_list(window, cx);
        v_flex()
            .id("transfer-picker")
            .track_focus(&self.focus)
            .w_full()
            .gap(px(8.))
            .child(self.crumb_bar(cx))
            .child(
                div()
                    .w_full()
                    .h(px(LIST_HEIGHT))
                    .rounded(px(8.))
                    .bg(theme::row_hover())
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .p(px(4.))
                    .child(folders),
            )
            .children(self.blocked_note())
            .children(self.channel_list(cx))
    }
}

pub(super) fn open_transfer_picker(
    view: Entity<ConversationView>,
    kind: TransferKind,
    source_folder: DriveFolder,
    root_path: LibraryPath,
    entries: Vec<DriveEntry>,
    window: &mut Window,
    cx: &mut App,
) {
    if entries.is_empty() {
        return;
    }
    let app = view.read(cx).app.clone();
    let other_channels = {
        let state = app.read(cx);
        (state.sidebar.channels_once())
            .map(|(team, channel)| {
                (
                    channel.id.clone(),
                    format!("{} / {}", team.team.name, channel.name),
                )
            })
            .collect::<Vec<_>>()
    };
    let excluded_folder_ids: HashSet<String> = entries
        .iter()
        .filter(|entry| entry.is_folder())
        .map(|entry| entry.id.clone())
        .collect();
    let title = kind.title(&entries);
    let confirm_label = kind.confirm_label();
    // A linked folder lies in another library, and its items move only within that one.
    let initial_root = root_path
        .crumbs()
        .iter()
        .find(|crumb| crumb.folder.drive_id == source_folder.drive_id)
        .cloned()
        .map(LibraryPath::new)
        .unwrap_or(root_path);
    let picker = cx.new(|cx| {
        let mut picker = TransferPicker {
            kind,
            app,
            view: view.downgrade(),
            source_folder: source_folder.clone(),
            excluded_folder_ids,
            path: initial_root,
            folders: Vec::new(),
            other_channels,
            loading: false,
            error: None,
            load_seq: 0,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            cursor: ListCursor::new(TRANSFER_CURSOR_TAG, cx),
            listed: String::new(),
            channels_scroll: StopScroll::default(),
        };
        picker.load_current(cx);
        picker
    });
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let picker_confirm = picker.clone();
        let view_confirm = view.clone();
        let entries_confirm = entries.clone();
        let source_confirm = source_folder.clone();
        let can_confirm = picker.read(cx).can_confirm();
        let footer = DialogFooter::new()
            .child(
                Button::new("transfer-picker-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("transfer-picker-confirm")
                    .primary()
                    .label(confirm_label.clone())
                    .disabled(!can_confirm)
                    .on_click(move |_, window, cx| {
                        let destination = picker_confirm.read(cx).path.current().clone();
                        window.close_dialog(cx);
                        view_confirm.update(cx, |view, cx| {
                            view.start_library_transfer(
                                kind,
                                source_confirm.clone(),
                                entries_confirm.clone(),
                                destination,
                                cx,
                            );
                        });
                    }),
            );
        dialog
            .title(title.clone())
            .w(px(DIALOG_WIDTH))
            .child(picker.clone())
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
}

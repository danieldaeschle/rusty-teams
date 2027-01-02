use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{RoleOverride, h_flex, v_flex};
use gpui_kit::*;

use app_ui_kit::spoken::{
    SpokenControl as _, announcement, counted, joined, read_heading, read_text,
};

use super::widgets::{icon, symbol};
use crate::app_state::AppState;
use crate::downloads::{
    self, DownloadEntry, DownloadKey, DownloadState, RevealTarget, percent_label,
};
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};

const CARD_WIDTH: f32 = 520.;
const CARD_PADDING: f32 = 16.;
const MAX_POPOVER_HEIGHT: f32 = 400.;
const MAX_ROWS_HEIGHT: f32 = 300.;
const SECTION_GAP: f32 = 12.;
const ROW_GAP: f32 = 4.;
const CLOSE_SIZE: f32 = 28.;
const ICON_SIZE: f32 = 18.;
const PROGRESS_WIDTH: f32 = 120.;
const PROGRESS_HEIGHT: f32 = 4.;

pub const DOWNLOADS_DIALOG_TAG: &str = "downloads-dialog";
pub const DOWNLOADS_EMPTY_TAG: &str = "downloads-dialog/empty";

pub fn row_selector(index: usize) -> String {
    format!("downloads-dialog/row-{index}")
}

pub const DOWNLOADS_BUTTON_TAG: &str = "title-downloads";
pub const DOWNLOADS_PEEK_TAG: &str = "title-downloads/peek";

/// The title bar Downloads button. Like Teams it only shows while a download runs and for 10 s
/// after the last one ends; otherwise "Downloads" in the "..." menu opens the popover below "...".
pub fn downloads_button(
    app: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    if !app.read(cx).downloads_button_shown() {
        return None;
    }
    let popover = downloads_popover(app, window, cx).trigger(
        Button::new("title-downloads-button")
            .ghost()
            .compact()
            .icon(IconName::Download)
            .tooltip(tr("downloads.title")),
    );
    let peek = downloads_peek(app, window, cx);
    Some(
        div()
            .debug_selector(|| DOWNLOADS_BUTTON_TAG.into())
            .relative()
            .flex_none()
            .child(popover)
            .children(peek)
            .into_any_element(),
    )
}

/// Said when a download starts and when the last one ends, wherever the list is.
pub(super) fn downloads_news(app: &AppState) -> Option<impl IntoElement> {
    let news = app.download_news()?;
    Some(announcement(
        ("downloads-news", news.number),
        news.words.clone(),
    ))
}

/// The list Teams shows for a moment when a download starts. Unlike the popover it is an overlay
/// that never takes focus, so typing in the composer goes on.
fn downloads_peek(app: &Entity<AppState>, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let state = app.read(cx);
    if !state.downloads_peek || state.downloads_open {
        return None;
    }
    let slot = window.use_keyed_state("downloads-peek-panel", cx, |_, _| {
        Rc::new(RefCell::new(None::<Entity<DownloadsDialog>>))
    });
    let slot = slot.read(cx).clone();
    let existing = slot.borrow().clone();
    let panel = existing.unwrap_or_else(|| {
        let app = app.clone();
        let created = cx.new(|cx| DownloadsDialog::new(app, WeakEntity::new_invalid(), cx));
        *slot.borrow_mut() = Some(created.clone());
        created
    });
    let dismiss_app = app.clone();
    Some(
        div()
            .absolute()
            .right_0()
            .bottom_0()
            .size_0()
            .child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .offset(point(px(0.), px(8.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(
                            div()
                                .debug_selector(|| DOWNLOADS_PEEK_TAG.into())
                                .rounded(px(8.))
                                .overflow_hidden()
                                .flyout_surface()
                                .occlude()
                                .on_mouse_down_out(move |_, _, cx| {
                                    dismiss_app.update(cx, |state, cx| state.end_downloads_peek(cx))
                                })
                                .child(panel),
                        ),
                )
                .with_priority(2),
            )
            .into_any_element(),
    )
}

/// The popover for "Downloads" in the "..." menu while the title bar has no Downloads button:
/// an empty anchor at the bottom-right corner of the "..." button it sits in.
pub fn downloads_menu_anchor(
    app: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    if app.read(cx).downloads_button_shown() {
        return None;
    }
    let popover = downloads_popover(app, window, cx).trigger(
        Button::new("downloads-menu-anchor")
            .ghost()
            .size_0()
            .p_0()
            .role(RoleOverride::Presentational)
            .tab_stop(false),
    );
    Some(
        div()
            .absolute()
            .right_0()
            .bottom_0()
            .size_0()
            .child(popover)
            .into_any_element(),
    )
}

fn downloads_popover(app: &Entity<AppState>, window: &mut Window, cx: &mut App) -> Popover {
    let open = app.read(cx).downloads_open;
    let open_app = app.clone();
    let app = app.clone();
    let slot = window.use_keyed_state("downloads-panel", cx, |_, _| {
        Rc::new(RefCell::new(None::<Entity<DownloadsDialog>>))
    });
    let panel = slot.read(cx).clone();
    let reset = panel.clone();
    Popover::new("downloads-popover")
        .accessibility_label(tr("downloads.title"))
        .anchor(Anchor::TopRight)
        .offset(px(8.))
        .p(px(0.))
        .open(open)
        .on_open_change(move |open, _, cx| {
            if !*open {
                reset.borrow_mut().take();
            }
            open_app.update(cx, |state, cx| state.set_downloads_open(*open, cx));
        })
        .content(move |_, _, cx| {
            if let Some(existing) = panel.borrow().clone() {
                return existing;
            }
            let popover = cx.entity().downgrade();
            let app = app.clone();
            let created = cx.new(|cx| DownloadsDialog::new(app, popover, cx));
            *panel.borrow_mut() = Some(created.clone());
            created
        })
}

pub struct DownloadsDialog {
    app: Entity<AppState>,
    popover: WeakEntity<PopoverState>,
    _subscription: Subscription,
}

impl DownloadsDialog {
    fn new(
        app: Entity<AppState>,
        popover: WeakEntity<PopoverState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&app, |_, _, cx| cx.notify());
        DownloadsDialog {
            app,
            popover,
            _subscription: subscription,
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popover
            .update(cx, |popover, cx| popover.dismiss(window, cx))
            .ok();
        self.app
            .update(cx, |state, cx| state.end_downloads_peek(cx));
    }

    fn retry(&mut self, key: DownloadKey, cx: &mut Context<Self>) {
        if self
            .app
            .update(cx, |state, cx| state.retry_bulk_download(&key, None, cx))
            .is_some()
        {
            return;
        }
        let Some(request) = self.app.read(cx).download_request(&key) else {
            return;
        };
        let (demo, ask) = {
            let state = self.app.read(cx);
            (state.mode.demo, downloads::load_ask_where(&state.store))
        };
        let directory = if demo {
            downloads::demo_directory()
        } else {
            downloads::downloads_directory()
        };
        let name = downloads::free_name(&directory, &request.card.name);
        if !ask {
            self.app.update(cx, |state, cx| {
                state.start_download(
                    key,
                    request.card,
                    request.source,
                    directory.join(name),
                    false,
                    cx,
                );
            });
            return;
        }
        let receiver = cx.prompt_for_new_path(&directory, Some(&name));
        let app = self.app.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(target))) = receiver.await {
                cx.update(|cx| {
                    let replace = target.exists();
                    app.update(cx, |state, cx| {
                        state.start_download(
                            key,
                            request.card,
                            request.source,
                            target,
                            replace,
                            cx,
                        );
                    });
                });
            }
        })
        .detach();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(4.))
            .px(px(CARD_PADDING))
            .pt(px(CARD_PADDING))
            .pb(px(10.))
            .border_b(px(1.))
            .border_color(theme::border())
            .child(
                read_heading("downloads-title", tr("downloads.title"))
                    .flex_1()
                    .pl(px(4.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Button::new("downloads-folder")
                    .ghost()
                    .compact()
                    .icon(IconName::FolderOpen)
                    .tooltip(tr("downloads.show_in_folder"))
                    .on_click(|_, _, cx| {
                        let directory = downloads::downloads_directory();
                        if directory.exists() {
                            cx.open_with_system(&directory);
                        }
                    }),
            )
            .child(
                div()
                    .id("downloads-close")
                    .debug_selector(|| "downloads-close".into())
                    .size(px(CLOSE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .button_named(tr("common.close"))
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }

    fn row(&self, entry: &DownloadEntry, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let state = self.state_view(entry, cx);
        let failed_reason = match &entry.state {
            DownloadState::Failed(reason) => Some(reason.clone()),
            _ => None,
        };
        h_flex()
            .id(row_id(&entry.key))
            .debug_selector(move || row_selector(index))
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(12.))
            .px(px(6.))
            .py(px(8.))
            .rounded(px(6.))
            .child(icon(IconName::Download, ICON_SIZE, theme::text_muted()))
            .child(
                v_flex()
                    .id("downloads-row-text")
                    .text_reading(self.row_words(entry, cx))
                    .flex_1()
                    .min_w_0()
                    .gap(px(ROW_GAP))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(entry.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_caption())
                            .text_color(theme::text_muted())
                            .child(entry.source.clone()),
                    )
                    .children(failed_reason.map(|reason| {
                        div()
                            .truncate()
                            .text_size(theme::text_caption())
                            .text_color(theme::red_soft())
                            .child(tr_with("downloads.failed", &[("reason", reason.as_str())]))
                    })),
            )
            .child(state)
    }

    fn row_words(&self, entry: &DownloadEntry, cx: &App) -> String {
        let stopping = self.app.read(cx).folder_archive_stopping(&entry.key);
        let state = match &entry.state {
            DownloadState::Saving(_) if stopping => tr("shared_tab.folder_archive_stopping"),
            DownloadState::Saving(percent) => {
                counted(&tr("base.download.saving"), percent_label(*percent))
            }
            DownloadState::Saved(_) => tr("shared_tab.saved"),
            DownloadState::Failed(reason) => {
                tr_with("downloads.failed", &[("reason", reason.as_str())])
            }
        };
        joined([entry.name.clone(), entry.source.clone(), state])
    }

    fn state_view(&self, entry: &DownloadEntry, cx: &mut Context<Self>) -> AnyElement {
        match &entry.state {
            DownloadState::Saving(percent) => {
                if self.app.read(cx).folder_archive_stopping(&entry.key) {
                    return div()
                        .flex_none()
                        .max_w(px(140.))
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(tr("shared_tab.folder_archive_stopping"))
                        .into_any_element();
                }
                let fraction = downloads::progress_fraction(Some(&entry.state)).unwrap_or(0.);
                let can_cancel = self.app.read(cx).can_cancel_folder_archive(&entry.key);
                let key = entry.key.clone();
                let progress = v_flex()
                    .flex_none()
                    .items_end()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(theme::text_caption())
                            .text_color(theme::text_muted())
                            .child(percent_label(*percent)),
                    )
                    .child(
                        div()
                            .w(px(PROGRESS_WIDTH))
                            .h(px(PROGRESS_HEIGHT))
                            .rounded_full()
                            .bg(theme::surface_raised())
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(theme::accent())
                                    .w(relative(fraction)),
                            ),
                    );
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(progress)
                    .children(can_cancel.then(|| {
                        action_button(
                            "downloads-cancel-archive",
                            &entry.name,
                            IconName::X,
                            tr("common.cancel"),
                            cx.listener(move |this, _, _, cx| {
                                this.app
                                    .update(cx, |state, cx| state.cancel_folder_archive(&key, cx))
                            }),
                        )
                    }))
                    .into_any_element()
            }
            DownloadState::Saved(path) => {
                let open_path = path.clone();
                let reveal_path = path.clone();
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .child(action_button(
                        "downloads-open",
                        &entry.name,
                        IconName::ExternalLink,
                        tr("common.open"),
                        move |_, _, cx| open_download(&open_path, cx),
                    ))
                    .child(action_button(
                        "downloads-reveal",
                        &entry.name,
                        IconName::FolderOpen,
                        tr("downloads.show_in_folder"),
                        move |_, _, cx| reveal_download(&reveal_path, cx),
                    ))
                    .into_any_element()
            }
            DownloadState::Failed(_) => {
                if self.app.read(cx).download_request(&entry.key).is_none() {
                    return div().flex_none().into_any_element();
                }
                let key = entry.key.clone();
                action_button(
                    "downloads-retry",
                    &entry.name,
                    IconName::RefreshCw,
                    tr("common.retry"),
                    cx.listener(move |this, _, _, cx| this.retry(key.clone(), cx)),
                )
                .into_any_element()
            }
        }
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        let entries: Vec<DownloadEntry> = {
            let state = self.app.read(cx);
            state.downloads.entries().iter().rev().cloned().collect()
        };
        if entries.is_empty() {
            return v_flex()
                .debug_selector(|| DOWNLOADS_EMPTY_TAG.into())
                .w_full()
                .items_center()
                .justify_center()
                .py(px(32.))
                .text_size(theme::text_label())
                .text_color(theme::text_muted())
                .child(read_text("downloads-empty", tr("downloads.empty")))
                .into_any_element();
        }
        v_flex()
            .id("downloads-rows")
            .debug_selector(|| "downloads-rows".into())
            .w_full()
            .max_h(px(MAX_ROWS_HEIGHT))
            .gap(px(2.))
            .overflow_y_scrollbar()
            .children(
                entries
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| self.row(entry, index, cx)),
            )
            .into_any_element()
    }
}

fn open_download(path: &Path, cx: &mut App) {
    if path.exists() {
        cx.open_with_system(path);
    } else {
        reveal_download(path, cx);
    }
}

fn reveal_download(path: &Path, cx: &mut App) {
    let folder = downloads::saved_folder(path);
    match downloads::reveal_target(path, path.exists(), folder) {
        RevealTarget::File(path) => downloads::reveal_in_file_manager(&path),
        RevealTarget::Folder(folder) => cx.open_with_system(&folder),
    }
}

/// Newer downloads move a row down, so it is not known by its place.
fn row_id(key: &DownloadKey) -> ElementId {
    SharedString::from(format!("{key:?}")).into()
}

fn action_button(
    id: &'static str,
    file: &str,
    icon_name: IconName,
    label: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .accessibility_label(counted(&label, file))
        .ghost()
        .compact()
        .flex_none()
        .icon(icon_name)
        .label(label)
        .on_click(on_click)
}

impl Render for DownloadsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(cx);
        v_flex()
            .id(DOWNLOADS_DIALOG_TAG)
            .debug_selector(|| DOWNLOADS_DIALOG_TAG.into())
            .w(px(CARD_WIDTH))
            .max_w(relative(1.))
            .max_h(px(MAX_POPOVER_HEIGHT))
            .gap(px(0.))
            .text_color(theme::text())
            .occlude()
            .child(self.header(cx))
            .child(
                v_flex()
                    .w_full()
                    .px(px(CARD_PADDING))
                    .pt(px(SECTION_GAP))
                    .pb(px(CARD_PADDING))
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{DOWNLOADS_DIALOG_TAG, DOWNLOADS_EMPTY_TAG, DownloadsDialog};
    use crate::app_state::AppState;
    use app_base::downloads::DownloadKey;
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, WeakEntity, Window, component::v_flex, px,
    };
    use std::{path::PathBuf, sync::Arc};

    struct NaturalHeightDialog {
        dialog: Entity<DownloadsDialog>,
    }

    impl Render for NaturalHeightDialog {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex().child(self.dialog.clone())
        }
    }

    #[gpui_kit::test]
    fn downloads_dialog_saved_row_has_visible_intrinsic_height(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let app = cx.new(|_| {
                let mut app = AppState::new(store, Default::default());
                let key = DownloadKey::new("demo", "archive-1", "");
                assert!(app.downloads.begin(&key, "Specs.zip", "General"));
                app.downloads.finish(&key, Ok(PathBuf::from("Specs.zip")));
                assert_eq!(app.downloads.saved_entries().len(), 1);
                app
            });
            let dialog = cx.new(|cx| DownloadsDialog::new(app, WeakEntity::new_invalid(), cx));
            NaturalHeightDialog { dialog }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let card = cx.debug_bounds(DOWNLOADS_DIALOG_TAG).unwrap();
        let row = cx
            .debug_bounds("downloads-dialog/row-0")
            .expect("saved row exists");
        let body = cx
            .debug_bounds("downloads-rows")
            .expect("scroll body exists");
        assert!(row.size.height > px(0.) && body.size.height > px(0.));
        assert!(row.origin.y > card.origin.y + px(20.));
        assert!(row.origin.y + row.size.height <= card.origin.y + card.size.height);
        assert!(card.size.height < px(super::MAX_POPOVER_HEIGHT));
    }

    #[gpui_kit::test]
    fn downloads_dialog_empty_state_has_visible_intrinsic_height(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let app = cx.new(|_| AppState::new(store, Default::default()));
            let dialog = cx.new(|cx| DownloadsDialog::new(app, WeakEntity::new_invalid(), cx));
            NaturalHeightDialog { dialog }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let card = cx.debug_bounds(DOWNLOADS_DIALOG_TAG).unwrap();
        let empty = cx
            .debug_bounds(DOWNLOADS_EMPTY_TAG)
            .expect("empty state exists");
        assert!(empty.size.height > px(0.));
        assert!(empty.origin.y + empty.size.height <= card.origin.y + card.size.height);
    }
}

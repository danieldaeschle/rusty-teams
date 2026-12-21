use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::widgets::{icon, symbol};
use crate::app_state::AppState;
use crate::downloads::{
    self, DownloadEntry, DownloadKey, DownloadState, RevealTarget, percent_label,
};
use crate::i18n::{tr, tr_with};
use crate::theme;

const CARD_WIDTH: f32 = 520.;
const CARD_PADDING: f32 = 16.;
const MAX_POPOVER_HEIGHT: f32 = 400.;
const SECTION_GAP: f32 = 12.;
const ROW_GAP: f32 = 4.;
const CLOSE_SIZE: f32 = 28.;
const ICON_SIZE: f32 = 18.;
const PROGRESS_WIDTH: f32 = 120.;
const PROGRESS_HEIGHT: f32 = 4.;

pub const DOWNLOADS_DIALOG_TAG: &str = "downloads-dialog";
pub const DOWNLOADS_EMPTY_TAG: &str = "downloads-dialog/empty";
pub const DOWNLOADS_BUTTON_TAG: &str = "title-downloads";

pub fn row_selector(index: usize) -> String {
    format!("downloads-dialog/row-{index}")
}

/// The title-bar Downloads button: an arrow-down icon that opens the Downloads popover below it.
pub fn downloads_button(app: &Entity<AppState>, window: &mut Window, cx: &mut App) -> AnyElement {
    let app = app.clone();
    let slot = window.use_keyed_state("downloads-panel", cx, |_, _| {
        Rc::new(RefCell::new(None::<Entity<DownloadsDialog>>))
    });
    let panel = slot.read(cx).clone();
    let reset = panel.clone();
    let trigger = div()
        .debug_selector(|| DOWNLOADS_BUTTON_TAG.into())
        .flex_none()
        .child(
            Popover::new("downloads-popover")
                .anchor(Anchor::TopRight)
                .offset(px(8.))
                .p(px(0.))
                .trigger(
                    Button::new("title-downloads-button")
                        .ghost()
                        .compact()
                        .icon(IconName::Download)
                        .tooltip(tr("downloads.title")),
                )
                .on_open_change(move |open, _, _| {
                    if !*open {
                        reset.borrow_mut().take();
                    }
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
                }),
        );
    trigger.into_any_element()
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
    }

    fn retry(&mut self, key: DownloadKey, cx: &mut Context<Self>) {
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
                div()
                    .flex_1()
                    .pl(px(4.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("downloads.title")),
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
                    .aria_label(tr("common.close"))
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }

    fn row(&self, entry: &DownloadEntry, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let state = self.state_view(entry, index, cx);
        let failed_reason = match &entry.state {
            DownloadState::Failed(reason) => Some(reason.clone()),
            _ => None,
        };
        h_flex()
            .id(SharedString::from(row_selector(index)))
            .debug_selector(move || row_selector(index))
            .w_full()
            .items_center()
            .gap(px(12.))
            .px(px(6.))
            .py(px(8.))
            .rounded(px(6.))
            .child(icon(IconName::Download, ICON_SIZE, theme::text_muted()))
            .child(
                v_flex()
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

    fn state_view(
        &self,
        entry: &DownloadEntry,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &entry.state {
            DownloadState::Saving(percent) => {
                let fraction = downloads::progress_fraction(Some(&entry.state)).unwrap_or(0.);
                v_flex()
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
                    )
                    .into_any_element()
            }
            DownloadState::Saved(path) => {
                let open_path = path.clone();
                let reveal_path = path.clone();
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .child(action_button(
                        format!("downloads-open-{index}"),
                        IconName::ExternalLink,
                        tr("common.open"),
                        move |_, _, cx| open_download(&open_path, cx),
                    ))
                    .child(action_button(
                        format!("downloads-reveal-{index}"),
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
                    format!("downloads-retry-{index}"),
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
                .child(tr("downloads.empty"))
                .into_any_element();
        }
        v_flex()
            .id("downloads-rows")
            .w_full()
            .flex_1()
            .min_h_0()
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

fn action_button(
    id: String,
    icon_name: IconName,
    label: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(SharedString::from(id))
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
                    .flex_1()
                    .min_h_0()
                    .px(px(CARD_PADDING))
                    .pt(px(SECTION_GAP))
                    .pb(px(CARD_PADDING))
                    .child(body),
            )
    }
}

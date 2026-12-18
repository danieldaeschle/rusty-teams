use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::widgets::{icon, symbol};
use crate::app_state::AppState;
use crate::downloads::{
    self, DownloadEntry, DownloadKey, DownloadState, RevealTarget, percent_label,
};
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};
use crate::window_corners::WindowCorners as _;

const CARD_WIDTH: f32 = 560.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_MARGIN: f32 = 32.;
const SECTION_GAP: f32 = 12.;
const ROW_GAP: f32 = 4.;
const BACKDROP_OPACITY: f32 = 0.55;
const CLOSE_SIZE: f32 = 28.;
const ICON_SIZE: f32 = 18.;
const PROGRESS_WIDTH: f32 = 120.;
const PROGRESS_HEIGHT: f32 = 4.;
const LIST_MAX_HEIGHT: f32 = 420.;

pub const DOWNLOADS_DIALOG_TAG: &str = "downloads-dialog";
pub const DOWNLOADS_EMPTY_TAG: &str = "downloads-dialog/empty";

pub fn row_selector(index: usize) -> String {
    format!("downloads-dialog/row-{index}")
}

pub enum DownloadsDialogEvent {
    Close,
    Retry(DownloadKey),
}

pub struct DownloadsDialog {
    app: Entity<AppState>,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl EventEmitter<DownloadsDialogEvent> for DownloadsDialog {}

impl DownloadsDialog {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let subscription = cx.observe(&app, |_, _, cx| cx.notify());
        DownloadsDialog {
            app,
            focus_handle,
            _subscription: subscription,
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" {
            return;
        }
        cx.emit(DownloadsDialogEvent::Close);
        cx.stop_propagation();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(SECTION_GAP))
            .child(
                div()
                    .flex_1()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("downloads.title")),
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
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DownloadsDialogEvent::Close)))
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
            .px(px(10.))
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
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(entry.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(theme::text_muted())
                            .child(entry.source.clone()),
                    )
                    .children(failed_reason.map(|reason| {
                        div()
                            .truncate()
                            .text_size(px(11.))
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
                            .text_size(px(11.))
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
                    cx.listener(move |_, _, _, cx| {
                        cx.emit(DownloadsDialogEvent::Retry(key.clone()))
                    }),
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
                .text_size(px(13.))
                .text_color(theme::text_muted())
                .child(tr("downloads.empty"))
                .into_any_element();
        }
        v_flex()
            .id("downloads-rows")
            .w_full()
            .flex_1()
            .min_h_0()
            .max_h(px(LIST_MAX_HEIGHT))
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(cx);
        div()
            .id("downloads-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(CARD_MARGIN))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("downloads-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DownloadsDialogEvent::Close))),
            )
            .child(
                v_flex()
                    .id(DOWNLOADS_DIALOG_TAG)
                    .debug_selector(|| DOWNLOADS_DIALOG_TAG.into())
                    .track_focus(&self.focus_handle)
                    .w(px(CARD_WIDTH))
                    .max_w(relative(1.))
                    .max_h(relative(1.))
                    .p(px(CARD_PADDING))
                    .gap(px(SECTION_GAP))
                    .rounded(px(CARD_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .child(self.header(cx))
                    .child(body),
            )
    }
}

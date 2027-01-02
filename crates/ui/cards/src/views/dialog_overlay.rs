use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::adaptive_card::{card_text, card_view};
use super::avatar::square_avatar;
use super::image_memory::bounded;
use super::widgets::symbol;
use crate::app_state::{AppHandle, AppState};
use crate::card_state::TaskDialogState;
use crate::i18n::tr;
use crate::task_dialog::UrlDialogFrame;
use crate::theme::{self, ElevatedSurface as _};
use crate::window_corners::WindowCorners as _;

const BACKDROP_OPACITY: f32 = 0.55;
const PANEL_MARGIN: f32 = 32.;
const PANEL_RADIUS: f32 = 10.;
const PANEL_PADDING: f32 = 16.;
const HEADER_GAP: f32 = 12.;
const TITLE_SIZE: f32 = 15.;
const CLOSE_SIZE: f32 = 28.;
const CLOSE_ICON_SIZE: f32 = 16.;
const MIN_WIDTH: f32 = 360.;
const CARD_CHROME: f32 = 2. * 12. + 2.;
pub const TASK_DIALOG_BODY_TAG: &str = "task-dialog-body";
const URL_HEADER_HEIGHT: f32 = 60.;
const URL_HEADER_PADDING: f32 = 16.;
const APP_ICON_SIZE: f32 = 32.;
const APP_ICON_RADIUS: f32 = 6.;
const APP_NAME_SIZE: f32 = 14.;
const DIALOG_TITLE_SIZE: f32 = 12.;

pub fn render_task_dialog(state: &AppState, window: &Window, cx: &App) -> Option<AnyElement> {
    let dialog = state.task_dialog.as_ref()?;
    Some(
        div()
            .id("task-dialog-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("task-dialog-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(|_, _, cx| close(cx)),
            )
            .child(panel(dialog, window, cx))
            .into_any_element(),
    )
}

fn panel(dialog: &TaskDialogState, window: &Window, cx: &App) -> Stateful<Div> {
    let body_height = f32::from(window.viewport_size().height)
        - 2. * (PANEL_MARGIN + PANEL_PADDING)
        - HEADER_GAP
        - CLOSE_SIZE;
    let width = (dialog
        .width
        .width_in(f32::from(window.viewport_size().width))
        + CARD_CHROME)
        .max(MIN_WIDTH);
    let text = window
        .is_a11y_active()
        .then(|| card_text(&dialog.card, &dialog.scope, cx));
    v_flex()
        .id("task-dialog")
        .role(Role::Dialog)
        .aria_label(dialog.title.clone())
        .w(px(width))
        .max_w(relative(1.))
        .max_h(relative(1.))
        .m(px(PANEL_MARGIN))
        .p(px(PANEL_PADDING))
        .gap(px(HEADER_GAP))
        .rounded(px(PANEL_RADIUS))
        .dialog_surface()
        .text_color(theme::text())
        .occlude()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(HEADER_GAP))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(TITLE_SIZE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(dialog.title.clone()),
                )
                .child(
                    div()
                        .id("task-dialog-close")
                        .button_named(tr("common.close"))
                        .size(px(CLOSE_SIZE))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::popup_hover()))
                        .on_click(|_, _, cx| close(cx))
                        .child(symbol("close", CLOSE_ICON_SIZE, theme::text_muted())),
                ),
        )
        .child(
            div()
                .id("task-dialog-body")
                .debug_selector(|| TASK_DIALOG_BODY_TAG.into())
                .w_full()
                .max_h(px(body_height.max(0.)))
                .overflow_y_scrollbar()
                .child(
                    div()
                        .id("task-dialog-card")
                        .role(Role::Group)
                        .aria_label(text.unwrap_or_default())
                        .child(card_view(&dialog.card, &dialog.scope, None, cx)),
                ),
        )
}

fn close(cx: &mut App) {
    cx.global::<AppHandle>()
        .0
        .clone()
        .update(cx, |state, cx| state.close_task_dialog(cx));
}

/// A URL dialog like Teams draws it: the app's icon and name over the dialog's title, a close
/// button, and the app's page (a WebView2 embed placed on the body) at the size the app asked for.
/// The panel's width and its body's height: the share or pixels the app asked for, kept inside the
/// window with a margin, the header above the body, and no narrower than a card dialog unless the
/// window itself is.
fn url_dialog_size(
    frame: &UrlDialogFrame,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let width = frame
        .width
        .width_in(viewport_width)
        .min(viewport_width - 2. * PANEL_MARGIN)
        .max(MIN_WIDTH.min(viewport_width));
    let body_height = frame
        .height
        .height_in(viewport_height)
        .min(viewport_height - 2. * PANEL_MARGIN - URL_HEADER_HEIGHT)
        .max(0.);
    (width, body_height)
}

pub fn render_url_dialog(state: &AppState, window: &Window, cx: &App) -> Option<AnyElement> {
    let frame = state.url_dialog.as_ref()?;
    let viewport = window.viewport_size();
    let (width, body_height) =
        url_dialog_size(frame, f32::from(viewport.width), f32::from(viewport.height));
    Some(
        div()
            .id("url-dialog-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("url-dialog-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(|_, _, cx| close_url(cx)),
            )
            .child(url_panel(state, frame, width, body_height))
            .into_any_element(),
    )
}

fn url_panel(
    state: &AppState,
    frame: &UrlDialogFrame,
    width: f32,
    body_height: f32,
) -> Stateful<Div> {
    let id = frame.id;
    let (heading, subtitle) = match &frame.app_name {
        Some(app_name) if !app_name.is_empty() => (app_name.clone(), Some(frame.title.clone())),
        _ => (frame.title.clone(), None),
    };
    v_flex()
        .id("url-dialog")
        .role(Role::Dialog)
        .aria_label(joined([
            heading.clone(),
            subtitle.clone().unwrap_or_default(),
        ]))
        .w(px(width))
        .rounded(px(PANEL_RADIUS))
        .overflow_hidden()
        .dialog_surface()
        .text_color(theme::text())
        .occlude()
        .child(
            h_flex()
                .h(px(URL_HEADER_HEIGHT))
                .flex_none()
                .px(px(URL_HEADER_PADDING))
                .items_center()
                .gap(px(HEADER_GAP))
                .child(app_icon(
                    state,
                    frame.app_icon.as_deref(),
                    &heading,
                    APP_ICON_SIZE,
                    APP_ICON_RADIUS,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(APP_NAME_SIZE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(heading),
                        )
                        .children(subtitle.map(|subtitle| {
                            div()
                                .text_size(px(DIALOG_TITLE_SIZE))
                                .text_color(theme::text_muted())
                                .truncate()
                                .child(subtitle)
                        })),
                )
                .child(
                    div()
                        .id("url-dialog-close")
                        .button_named(tr("common.close"))
                        .size(px(CLOSE_SIZE))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::popup_hover()))
                        .on_click(|_, _, cx| close_url(cx))
                        .child(symbol("close", CLOSE_ICON_SIZE, theme::text_muted())),
                ),
        )
        .child(
            div()
                .id("url-dialog-body")
                .w_full()
                .h(px(body_height))
                .flex_none()
                .bg(theme::background())
                .child(
                    // The page is a window of its own above the app, so what the app draws
                    // over the dialog (Settings, notifications) is cut out of it.
                    canvas(
                        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        move |bounds, hitbox, window, cx| {
                            let covers = window.blocking_bounds_over(&hitbox);
                            let shown = window.content_mask().bounds.intersect(&bounds);
                            let visible = shown.size.height > px(0.)
                                && !covers
                                    .iter()
                                    .any(|cover| cover.intersect(&bounds) == bounds);
                            #[cfg(windows)]
                            crate::task_dialog::hosted::place(
                                id,
                                bounds,
                                &covers,
                                window.scale_factor(),
                                visible,
                                cx,
                            );
                            #[cfg(not(windows))]
                            let _ = (id, covers, visible, cx);
                        },
                    )
                    .size_full(),
                ),
        )
}

/// The app's icon, or its initials while it loads or when it has none. An icon on Teams' own picture
/// store needs the account's token, so it is drawn from the file the engine fetched.
pub fn app_icon(
    state: &AppState,
    url: Option<&str>,
    name: &str,
    size: f32,
    radius: f32,
) -> AnyElement {
    let initials = {
        let name = name.to_owned();
        move || square_avatar(&name, &name, size, radius).into_any_element()
    };
    let source: Option<ImageSource> = match url {
        Some(url) if teams_core::is_account_image_url(url) => state
            .directory
            .image(url)
            .map(|entry| bounded(entry.path.clone())),
        Some(url) => Some(bounded(url.to_owned())),
        None => None,
    };
    match source {
        Some(source) => div()
            .size(px(size))
            .flex_none()
            .rounded(px(radius))
            .overflow_hidden()
            .child(
                img(source)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .with_loading(initials.clone())
                    .with_fallback(initials),
            )
            .into_any_element(),
        None => initials(),
    }
}

fn close_url(cx: &mut App) {
    cx.global::<AppHandle>()
        .0
        .clone()
        .update(cx, |state, cx| state.close_url_dialog(cx));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, px,
    };
    use store::Store;
    use teams_core::{BotReaction, FeedbackForm};

    use super::{
        MIN_WIDTH, PANEL_MARGIN, TASK_DIALOG_BODY_TAG, URL_HEADER_HEIGHT, render_task_dialog,
        url_dialog_size,
    };
    use crate::app_state::{AppHandle, AppState, Mode};
    use crate::task_dialog::{DialogLength, UrlDialogFrame};

    fn frame(width: DialogLength, height: DialogLength) -> UrlDialogFrame {
        UrlDialogFrame {
            id: 1,
            app_name: Some("Demo app".into()),
            app_icon: None,
            title: "Demo".into(),
            width,
            height,
        }
    }

    struct Shell(Entity<AppState>);

    impl Render for Shell {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |state, cx| {
                if let Some(dialog) = state.task_dialog.clone() {
                    state.ensure_card_inputs(&dialog.scope, &dialog.card, window, cx)
                }
            });
            div()
                .size_full()
                .children(render_task_dialog(self.0.read(cx), window, cx))
        }
    }

    #[gpui_kit::test]
    fn the_card_of_a_dialog_has_its_height(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            cx.set_global(AppHandle(app.clone()));
            app.update(cx, |state, cx| {
                state.rate_bot_answer(
                    "chat",
                    "m1",
                    None,
                    "Helper",
                    FeedbackForm::Teams,
                    BotReaction::Like,
                    cx,
                )
            });
        });
        let (_, visual) = cx.add_window_view(|_, _| Shell(app));
        visual.update(|window, cx| window.render_frame(cx));
        let body = visual.debug_bounds(TASK_DIALOG_BODY_TAG).unwrap();
        assert!(body.size.height > px(100.), "{body:?}");
    }

    #[test]
    fn a_large_dialog_takes_the_teams_share_of_the_window() {
        let size = url_dialog_size(
            &frame(DialogLength::Large, DialogLength::Large),
            1000.,
            700.,
        );
        assert_eq!(size, (600., 462.));
    }

    #[test]
    fn a_dialog_wider_or_taller_than_the_window_keeps_a_margin() {
        let size = url_dialog_size(
            &frame(DialogLength::Pixels(2000), DialogLength::Pixels(2000)),
            1000.,
            700.,
        );
        assert_eq!(
            size,
            (
                1000. - 2. * PANEL_MARGIN,
                700. - 2. * PANEL_MARGIN - URL_HEADER_HEIGHT
            )
        );
    }

    #[test]
    fn a_small_dialog_is_no_narrower_than_a_card_dialog() {
        let (width, _) = url_dialog_size(
            &frame(DialogLength::Small, DialogLength::Small),
            1000.,
            700.,
        );
        assert_eq!(width, MIN_WIDTH);
    }

    #[test]
    fn a_window_narrower_than_a_card_dialog_gives_its_own_width() {
        let (width, _) =
            url_dialog_size(&frame(DialogLength::Small, DialogLength::Small), 300., 700.);
        assert_eq!(width, 300.);
    }
}

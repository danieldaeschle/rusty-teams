//! The choice of how you show in what you share, like "Presenter mode" in the share menu of Teams.

use calling::PresenterMode;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_view::{DISABLED_OPACITY, camera_on};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use app_ui_kit::spoken::{SpokenControl as _, joined};

pub const PRESENTER_MODE_TAG: &str = "call-presenter-mode";
pub const SHARING_MODE_TAG: &str = "shell/islands/main/call-banners/sharing/presenter-mode";

const TILE_GAP: f32 = 4.;
const TILE_RADIUS: f32 = 6.;
const TILE_BORDER: f32 = 2.;
/// Narrower than this, the names of four tiles in a row get cut.
const ONE_ROW_FROM: f32 = 300.;
const CHECK_ICON: f32 = 16.;
const MENU_WIDTH: f32 = 240.;
const PICTURE_HEIGHT: f32 = 9. / 16.;

pub(super) fn mode_name(mode: PresenterMode) -> String {
    tr(match mode {
        PresenterMode::ContentOnly => "calls.presenter_mode.content_only",
        PresenterMode::Standout => "calls.presenter_mode.standout",
        PresenterMode::SideBySide => "calls.presenter_mode.side_by_side",
        PresenterMode::Reporter => "calls.presenter_mode.reporter",
    })
}

/// The mode the others see: without the camera there is only the content.
pub(super) fn shown_mode(state: &AppState) -> PresenterMode {
    if camera_on(state) {
        state.call_presenter_mode
    } else {
        PresenterMode::ContentOnly
    }
}

fn is_blocked(state: &AppState, mode: PresenterMode) -> bool {
    mode != PresenterMode::ContentOnly && !camera_on(state)
}

fn choose(app: &Entity<AppState>, mode: PresenterMode, cx: &mut App) {
    app.update(cx, |state, cx| {
        if !is_blocked(state, mode) {
            state.set_call_presenter_mode(mode, cx)
        }
    })
}

fn camera_hint() -> Div {
    div()
        .text_size(theme::text_caption())
        .text_color(theme::text_muted())
        .child(tr("calls.chrome.camera_on_first"))
}

/// A heading and one row for each mode. The menu is built once, so the rows read the camera and
/// the mode live. They stay open, so several modes can be tried in a row.
pub(super) fn mode_items(app: &Entity<AppState>) -> Vec<PopupMenuItem> {
    let heading_app = app.clone();
    let heading = PopupMenuItem::element(move |_, cx| {
        v_flex()
            .child(tr("calls.presenter_mode.title"))
            .when(!camera_on(heading_app.read(cx)), |heading| {
                heading.child(camera_hint())
            })
    })
    .aria_label(tr("calls.presenter_mode.title"))
    .disabled(true);
    let rows = PresenterMode::ALL.map(|mode| {
        let (render_app, toggled_app, inactive_app) = (app.clone(), app.clone(), app.clone());
        let app = app.clone();
        PopupMenuItem::element(move |_, cx| {
            let chosen = shown_mode(render_app.read(cx)) == mode;
            h_flex()
                .debug_selector(move || format!("call-menu/presenter-{}", mode.name()))
                .w_full()
                .gap(px(16.))
                .items_center()
                .justify_between()
                .child(mode_name(mode))
                .when(chosen, |row| {
                    row.child(icon(IconName::Check, CHECK_ICON, theme::accent()))
                })
        })
        .aria_label(mode_name(mode))
        .toggled_when(move |cx| shown_mode(toggled_app.read(cx)) == mode)
        .inactive_when(move |cx| is_blocked(inactive_app.read(cx), mode))
        .keep_open(true)
        .on_click(move |_, _, cx| choose(&app, mode, cx))
    });
    std::iter::once(heading).chain(rows).collect()
}

/// The button in the banner while you share, to change the mode without sharing again.
pub(super) fn mode_button(app: &Entity<AppState>) -> impl IntoElement {
    let app = app.clone();
    let face = div()
        .debug_selector(|| SHARING_MODE_TAG.into())
        .max_w_full()
        .min_h(px(26.))
        .py(px(2.))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(theme::on_accent().opacity(0.2))
        .text_color(theme::on_accent())
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .child(
            div()
                .min_w_0()
                .text_center()
                .child(tr("calls.presenter_mode.title")),
        );
    Button::new("call-sharing-mode")
        .accessibility_label(tr("calls.presenter_mode.title"))
        .ghost()
        .p_0()
        .h_auto()
        .max_w_full()
        .rounded_full()
        // Solid, so the colour of the open button stays away from the text made for the banner.
        .child(
            div()
                .max_w_full()
                .rounded_full()
                .bg(theme::accent())
                .child(face),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
            mode_items(&app)
                .into_iter()
                .fold(popup.min_w(px(MENU_WIDTH)), PopupMenu::item)
        })
}

/// The arrow keys go through the tiles like through radio buttons. The panel around them would
/// pick another window to share.
fn step_to_neighbour(
    app: &Entity<AppState>,
    mode: PresenterMode,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    if event.keystroke.modifiers.modified() {
        return;
    }
    let forward = match reading_key(&event.keystroke.key) {
        "right" | "down" => true,
        "left" | "up" => false,
        _ => return,
    };
    cx.stop_propagation();
    let place = PresenterMode::ALL.iter().position(|other| *other == mode);
    let neighbour = place.and_then(|place| {
        let next = if forward {
            place + 1
        } else {
            place.checked_sub(1)?
        };
        PresenterMode::ALL.get(next).copied()
    });
    let Some(neighbour) = neighbour else {
        return;
    };
    if forward {
        window.focus_next(cx);
    } else {
        window.focus_prev(cx);
    }
    choose(app, neighbour, cx);
}

/// The modes as pictures, for the share panel.
pub(super) fn mode_tiles(app: &Entity<AppState>, width: f32, cx: &App) -> AnyElement {
    let state = app.read(cx);
    let (chosen, camera) = (shown_mode(state), camera_on(state));
    let columns = if width >= ONE_ROW_FROM { 4. } else { 2. };
    let tile_width = ((width - TILE_GAP * (columns - 1.)) / columns).floor();
    let tiles = PresenterMode::ALL.map(|mode| {
        let (selected, blocked) = (chosen == mode, is_blocked(state, mode));
        let (app, key_app) = (app.clone(), app.clone());
        v_flex()
            .id(mode.name())
            .debug_selector(move || format!("{PRESENTER_MODE_TAG}/{}", mode.name()))
            .role(Role::RadioButton)
            .aria_label(if blocked {
                joined([mode_name(mode), tr("calls.chrome.camera_on_first")])
            } else {
                mode_name(mode)
            })
            .aria_toggled(selected.into())
            .aria_disabled(blocked)
            .w(px(tile_width))
            .flex_none()
            .gap(px(4.))
            .child(
                mode_picture(mode, tile_width - 2. * TILE_BORDER).map(|picture| {
                    div()
                        .rounded(px(TILE_RADIUS))
                        .border(px(TILE_BORDER))
                        .border_color(if selected {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .child(picture)
                }),
            )
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_size(theme::text_caption())
                    .child(mode_name(mode)),
            )
            // Enter chooses the mode, not "Share". A blocked tile keeps the focus, so the panel
            // still hears the keys when the camera goes off.
            .key_context("Button")
            .focusable()
            .tab_stop(true)
            .rounded(px(TILE_RADIUS))
            .focus_visible(|tile| tile.bg(theme::popup_hover()))
            .on_key_down(move |event, window, cx| {
                step_to_neighbour(&key_app, mode, event, window, cx)
            })
            .on_press(move |_, _, cx| choose(&app, mode, cx))
            .map(|tile| {
                if blocked {
                    tile.opacity(DISABLED_OPACITY)
                } else {
                    tile.cursor_pointer()
                }
            })
    });
    v_flex()
        .id(PRESENTER_MODE_TAG)
        .role(Role::RadioGroup)
        .aria_label(tr("calls.presenter_mode.title"))
        .w_full()
        .gap(px(8.))
        .child(
            v_flex()
                .text_size(theme::text_body())
                .child(tr("calls.presenter_mode.title"))
                .when(!camera, |heading| heading.child(camera_hint())),
        )
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(px(TILE_GAP))
                .children(tiles),
        )
        .into_any_element()
}

/// Where things are in the picture, as shares of it.
fn placed((left, top, width, height): (f32, f32, f32, f32)) -> Div {
    div()
        .absolute()
        .left(relative(left))
        .top(relative(top))
        .w(relative(width))
        .h(relative(height))
}

fn mode_picture(mode: PresenterMode, width: f32) -> Div {
    let height = (width * PICTURE_HEIGHT).round();
    let content = |at| {
        placed(at)
            .rounded(px(2.))
            .bg(theme::text_muted().opacity(0.35))
    };
    // A head over shoulders, `tall` of the height, standing on `floor`.
    let person = |center: f32, floor: f32, tall: f32| {
        let size = height * tall;
        let head = size * 0.45;
        let shoulders = size * 0.9;
        div()
            .absolute()
            .left(px(width * center - shoulders / 2.))
            .top(px(height * floor - size))
            .w(px(shoulders))
            .h(px(size))
            .child(
                div()
                    .absolute()
                    .left(px((shoulders - head) / 2.))
                    .top_0()
                    .size(px(head))
                    .rounded_full()
                    .bg(theme::accent()),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .w_full()
                    .h(px(size * 0.5))
                    .rounded_t(px(size * 0.3))
                    .bg(theme::accent()),
            )
    };
    let scene = div()
        .relative()
        .w(px(width))
        .h(px(height))
        .overflow_hidden()
        .rounded(px(TILE_RADIUS - TILE_BORDER))
        .bg(theme::background());
    match mode {
        PresenterMode::ContentOnly => scene.child(content((0.06, 0.1, 0.88, 0.8))),
        PresenterMode::Standout => scene
            .child(content((0.06, 0.1, 0.88, 0.8)))
            .child(person(0.78, 0.9, 0.45)),
        PresenterMode::SideBySide => scene
            .child(content((0.06, 0.2, 0.55, 0.6)))
            .child(
                placed((0.66, 0.2, 0.28, 0.6))
                    .rounded(px(2.))
                    .bg(theme::accent().opacity(0.25)),
            )
            .child(person(0.8, 0.8, 0.45)),
        PresenterMode::Reporter => scene
            .child(content((0.04, 0.2, 0.6, 0.6)))
            .child(person(0.78, 1., 0.72)),
    }
}

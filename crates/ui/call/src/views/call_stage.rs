use std::sync::Arc;
use std::time::Instant;

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_text};
use calling::VideoKey;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::window_corners::WindowCorners as _;

use gpui_kit::component::tooltip::Tooltip;

use super::covers::Covers;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{ShareStage, ZoomStep};
use crate::theme;

const STAGE_RADIUS: f32 = 12.;
const LABEL_OFFSET: f32 = 14.;
const STAGE_BACKGROUND: f32 = 0.04;
const LABEL_BACKGROUND: f32 = 0.6;
const LINE_HEIGHT: f32 = 20.;
const CHIP_HEIGHT: f32 = 30.;
const SHARE_FRAME_SELECTOR: &str = "call-stage-share-frame";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageMode {
    Docked,
    Fullscreen,
    PopOut,
}

fn stage_black() -> Hsla {
    hsla(0., 0., STAGE_BACKGROUND, 1.)
}

fn fitted_picture_size(stage_size: (f32, f32), image_size: (f32, f32)) -> (f32, f32) {
    crate::call::contain_size(stage_size, image_size)
}

fn label_chip(text: String) -> Div {
    h_flex()
        .absolute()
        .top(px(LABEL_OFFSET))
        .left(px(LABEL_OFFSET))
        .h(px(30.))
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .rounded_full()
        .bg(hsla(0., 0., 0., LABEL_BACKGROUND))
        .text_color(theme::white())
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .child(icon(IconName::ScreenShare, 15., theme::white()))
        .child(read_text("sharing-label", text))
}

fn picture(image: Option<Arc<RenderImage>>, stage: &ShareStage) -> AnyElement {
    let Some(image) = image else {
        return read_text("waiting", tr("calls.stage.waiting"))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::text_body())
            .text_color(theme::text_muted())
            .into_any_element();
    };
    let size = stage.size();
    let pixels = image.size(0);
    let image_size = fitted_picture_size(size, (pixels.width.0 as f32, pixels.height.0 as f32));
    let (offset_x, offset_y) = stage.view.offset(size);
    let zoom = stage.view.zoom();
    left_to_right(
        div().absolute().size_full().child(
            div()
                .absolute()
                .left(px(offset_x))
                .top(px(offset_y))
                .w(relative(zoom))
                .h(relative(zoom))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(ImageSource::Render(image))
                        .id(SHARE_FRAME_SELECTOR)
                        .debug_selector(|| SHARE_FRAME_SELECTOR.into())
                        .w(px(image_size.0 * zoom))
                        .h(px(image_size.1 * zoom))
                        .object_fit(ObjectFit::Contain),
                ),
        ),
    )
    .into_any_element()
}

pub(super) fn share_stage_size_changed(
    previous: Option<(f32, f32)>,
    current: Option<(f32, f32)>,
) -> bool {
    match (previous, current) {
        (Some(previous), Some(current)) => {
            (previous.0 - current.0).abs() > 1. || (previous.1 - current.1).abs() > 1.
        }
        (None, Some((width, height))) => width > 1. && height > 1.,
        (Some(_), None) => true,
        (None, None) => false,
    }
}

fn measure(stage: &ShareStage) -> impl IntoElement {
    let bounds = stage.bounds.clone();
    canvas(
        |_, _, _| {},
        move |area, _, window, _| {
            let measured = (
                f32::from(area.origin.x),
                f32::from(area.origin.y),
                f32::from(area.size.width),
                f32::from(area.size.height),
            );
            if bounds.get() != measured {
                bounds.set(measured);
                window.refresh();
            }
        },
    )
    .absolute()
    .size_full()
}

fn zoom_chip(app: &Entity<AppState>, stage: &ShareStage) -> Option<AnyElement> {
    if !stage.view.is_zoomed() {
        return None;
    }
    let app = app.clone();
    let zoom = format!("{}%", stage.view.percent());
    Some(
        div()
            .absolute()
            .top(px(LABEL_OFFSET))
            .right(px(LABEL_OFFSET))
            .debug_selector(|| "shell/islands/main/call-stage/share-content/zoom-chip".into())
            .child(
                h_flex()
                    .id("call-stage-zoom")
                    .h(px(CHIP_HEIGHT))
                    .px(px(12.))
                    .gap(px(8.))
                    .items_center()
                    .rounded_full()
                    .bg(hsla(0., 0., 0., LABEL_BACKGROUND))
                    .text_color(theme::white())
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(|chip| chip.opacity(0.85))
                    .tooltip(|window, cx| {
                        Tooltip::new(tr("calls.stage.reset_zoom")).build(window, cx)
                    })
                    .tab_stop_with_ring_inside()
                    .button_named(joined([tr("calls.stage.reset_zoom"), zoom.clone()]))
                    .child(icon(IconName::Search, 15., theme::white()))
                    .child(zoom)
                    .on_press(move |_, _, cx| {
                        cx.stop_propagation();
                        app.update(cx, |state, cx| state.zoom_share(ZoomStep::Reset, cx));
                    }),
            )
            .into_any_element(),
    )
}

pub fn popped_placeholder(app: &Entity<AppState>) -> AnyElement {
    let app = app.clone();
    v_flex()
        .id("call-stage-popped")
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .rounded(px(STAGE_RADIUS))
        .bg(stage_black())
        .text_size(theme::text_body())
        .text_color(theme::text_muted())
        .child(read_text("text", tr("calls.stage.popped")))
        .child(
            h_flex()
                .id("call-stage-bring-back")
                .h(px(CHIP_HEIGHT))
                .px(px(14.))
                .items_center()
                .rounded_full()
                .bg(theme::accent())
                .text_color(theme::on_accent())
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .hover(|button| button.opacity(0.9))
                .tab_stop_with_ring_inside()
                .button_named(tr("calls.stage.bring_back"))
                .child(tr("calls.stage.bring_back"))
                .on_press(move |_, _, cx| {
                    app.update(cx, |state, cx| state.return_stage_from_pop_out(cx))
                }),
        )
        .into_any_element()
}

/// `corners` rounds a stage that fills its window (pop-out, fullscreen overlay) like the window.
pub fn render_stage(
    app: &Entity<AppState>,
    state: &AppState,
    mode: StageMode,
    corners: Corners<Pixels>,
) -> Option<AnyElement> {
    if mode == StageMode::Docked && state.stage_fullscreen() {
        return None;
    }
    let call = state.call.as_ref()?;
    let label = call.model.sharing_label()?;
    let image = call.pictures.live(&VideoKey::Screen, Instant::now());
    let share_stage = &call.share_stage;
    let toggle_app = app.clone();
    let wheel_app = app.clone();
    let down_app = app.clone();
    let move_app = app.clone();
    let up_app = app.clone();
    let up_out_app = app.clone();
    let position = |point: Point<Pixels>| (f32::from(point.x), f32::from(point.y));
    Some(
        div()
            .id(match mode {
                StageMode::Docked => "call-stage",
                StageMode::Fullscreen => "call-stage-full",
                StageMode::PopOut => "call-stage-pop-out-window",
            })
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(stage_black())
            .when(mode == StageMode::Docked, |stage| {
                stage
                    .rounded(px(STAGE_RADIUS))
                    .debug_selector(|| "shell/islands/main/call-stage/share-content".into())
            })
            .when(mode != StageMode::Docked, |stage| stage.corners(corners))
            .map(|stage| {
                if share_stage.view.is_zoomed() {
                    stage.cursor_grab()
                } else {
                    stage.cursor_pointer()
                }
            })
            .on_scroll_wheel(move |event, _, cx| {
                if !event.modifiers.control {
                    return;
                }
                let scroll = f32::from(event.delta.pixel_delta(px(LINE_HEIGHT)).y);
                wheel_app.update(cx, |state, cx| {
                    state.zoom_share_wheel(scroll, position(event.position), cx)
                });
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                down_app.update(cx, |state, cx| {
                    state.begin_share_pan(position(event.position), cx)
                });
            })
            .on_mouse_move(move |event, _, cx| {
                // A drag that crosses the share, such as the side panel
                // edge, does not pan it.
                if event.pressed_button == Some(MouseButton::Left) && !cx.has_active_drag() {
                    move_app.update(cx, |state, cx| {
                        state.pan_share_to(position(event.position), cx)
                    });
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                up_app.update(cx, |state, cx| state.end_share_pan(cx));
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                up_out_app.update(cx, |state, cx| state.end_share_pan(cx));
            })
            .on_click(move |event, _, cx| {
                if mode != StageMode::PopOut && event.click_count() >= 2 {
                    toggle_app.update(cx, |state, cx| state.toggle_stage_fullscreen(cx));
                }
            })
            .child(measure(share_stage))
            .child(picture(image, share_stage))
            .child(label_chip(label))
            .children(zoom_chip(app, share_stage))
            .when(mode == StageMode::Fullscreen, |stage| {
                stage.child(
                    div()
                        .absolute()
                        .bottom(px(LABEL_OFFSET))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            read_text("full-window-hint", tr("calls.stage.full_window_hint"))
                                .px(px(12.))
                                .py(px(6.))
                                .rounded_full()
                                .bg(hsla(0., 0., 0., LABEL_BACKGROUND))
                                .text_size(theme::text_small())
                                .text_color(theme::white()),
                        ),
                )
            })
            .into_any_element(),
    )
}

pub fn render_stage_overlay(
    app: &Entity<AppState>,
    state: &AppState,
    covers: &Covers,
    corners: Corners<Pixels>,
) -> Option<AnyElement> {
    if !state.stage_fullscreen()
        || state
            .call
            .as_ref()
            .is_some_and(|call| call.share_stage.popped)
    {
        return None;
    }
    let stage = render_stage(app, state, StageMode::Fullscreen, corners)?;
    let overlay = v_flex()
        .id("call-stage-overlay")
        .group_named(tr("calls.stage.shared_content"))
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(stage_black())
        .corners(corners)
        .child(stage);
    Some(covers.shared_content(overlay))
}

#[cfg(test)]
mod tests {
    use super::{fitted_picture_size, share_stage_size_changed};

    #[test]
    fn fitted_picture_uses_measured_stage_size_for_wide_and_tall_frames() {
        let wide_stage = (3380., 973.);
        let wide_frame = fitted_picture_size(wide_stage, (1280., 720.));
        assert!((wide_frame.1 - wide_stage.1).abs() < 0.01);
        assert!((wide_frame.0 / wide_frame.1 - 1280. / 720.).abs() < 0.001);
        assert!(wide_frame.0 < wide_stage.0);

        let tall_frame = fitted_picture_size(wide_stage, (720., 1280.));
        assert!((tall_frame.1 - wide_stage.1).abs() < 0.01);
        assert!((tall_frame.0 / tall_frame.1 - 720. / 1280.).abs() < 0.001);
        assert!(tall_frame.0 < wide_stage.0);
    }

    #[test]
    fn stage_resize_detection_ignores_origin_and_small_rounding_changes() {
        assert!(!share_stage_size_changed(
            Some((800., 600.)),
            Some((800.5, 600.5)),
        ));
        assert!(share_stage_size_changed(
            Some((800., 600.)),
            Some((1200., 900.)),
        ));
    }
}

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::call::together::{SCENES, Scene};
use crate::i18n::tr;
use crate::remote_image::image_source;
use crate::theme;

const DIALOG_WIDTH: f32 = 600.;
const PICTURE_WIDTH: f32 = 176.;
const PICTURE_HEIGHT: f32 = 99.;
const LIST_HEIGHT: f32 = 320.;
const GAP: f32 = 12.;
const RADIUS: f32 = 8.;
const MARK: f32 = 2.;

struct ScenePicker {
    chosen: Option<&'static Scene>,
    current: Option<&'static Scene>,
}

impl ScenePicker {
    fn tile(&self, scene: &'static Scene, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chosen = self.chosen == Some(scene);
        v_flex()
            .id(scene.id)
            .debug_selector(|| format!("together-scene/{}", scene.id))
            .button_named(scene.name)
            .aria_toggled(chosen.into())
            .w(px(PICTURE_WIDTH + 2. * MARK))
            .gap(px(4.))
            .cursor_pointer()
            .on_press(cx.listener(move |picker, _, _, cx| {
                picker.chosen = Some(scene);
                cx.notify();
            }))
            .child(
                div()
                    .p(px(MARK))
                    .rounded(px(RADIUS + MARK))
                    .when(chosen, |frame| frame.bg(theme::accent()))
                    .child(
                        div()
                            .w(px(PICTURE_WIDTH))
                            .h(px(PICTURE_HEIGHT))
                            .rounded(px(RADIUS))
                            .overflow_hidden()
                            .bg(theme::row_hover())
                            .child(
                                img(image_source(&scene.picture_url()))
                                    .size_full()
                                    .rounded(px(RADIUS))
                                    .object_fit(ObjectFit::Cover),
                            ),
                    ),
            )
            .child(
                div()
                    .px(px(MARK))
                    .truncate()
                    .text_size(theme::text_small())
                    .child(scene.name),
            )
    }
}

impl Render for ScenePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiles: Vec<_> = SCENES.iter().map(|scene| self.tile(scene, cx)).collect();
        v_flex()
            .gap(px(GAP))
            .child(
                div()
                    .text_color(theme::text_muted())
                    .child(tr("calls.together.scene_detail")),
            )
            .child(
                div()
                    .id("together-scenes")
                    .max_h(px(LIST_HEIGHT))
                    .overflow_y_scroll()
                    .child(h_flex().flex_wrap().gap(px(GAP)).children(tiles)),
            )
    }
}

pub(super) fn open_scene_dialog(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let Some(call) = app.read(cx).call.as_ref() else {
        return;
    };
    let call_id = call.id;
    let shown = call.model.together.scene.as_deref();
    let current = SCENES.iter().find(|scene| Some(scene.id) == shown);
    let picker = cx.new(|_| ScenePicker {
        chosen: current,
        current,
    });
    let app = app.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (app, picker) = (app.clone(), picker.clone());
        let shown = picker.read(cx);
        let scene = shown.chosen.filter(|_| shown.chosen != shown.current);
        let cancel = Button::new("together-scene-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let apply = Button::new("together-scene-apply")
            .debug_selector(|| "together-scene-apply".into())
            .label(tr("calls.together.apply"))
            .primary()
            .disabled(scene.is_none())
            .on_click(move |_, window, cx| {
                app.update(cx, |state, _| {
                    let same_call = state.call.as_ref().map(|call| call.id) == Some(call_id);
                    if let Some(scene) = scene.filter(|_| same_call) {
                        state.choose_together_scene(scene);
                    }
                });
                window.close_dialog(cx);
            });
        dialog
            .title(tr("calls.together.choose_scene"))
            .w(px(DIALOG_WIDTH))
            .child(picker)
            .footer(DialogFooter::new().child(cancel).child(apply))
    });
}

use std::time::Instant;

use app_ui_kit::spoken::{SpokenControl as _, read_text};
use calling::VideoKey;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_share_gallery::view_switch_button;
use super::call_view::{camera_button, leave_button, mute_button, round_control, status_line};
use super::hand_badge::{RaisedHand, hand_badge, hand_outline};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{CallModel, CallWindows, Tile, TileState};
use crate::i18n::tr;
use crate::theme;

pub(super) const CONTROLS_HEIGHT: f32 = 44.;
pub(super) const CONTROL_SIZE: f32 = 30.;
pub(super) const WINDOW_RADIUS: f32 = 10.;
const WINDOW_BORDER: f32 = 2.;
const HIDE_BUTTON_SIZE: f32 = 24.;
pub const MINI_HIDE_TAG: &str = "call-mini-window-hide";
const SELF_VIEW_WIDTH: f32 = 80.;
const SELF_VIEW_HEIGHT: f32 = 45.;
const SPEAKER_AVATAR: f32 = 56.;
const CHIP_BACKGROUND: f32 = 0.6;
const SHADE_BACKGROUND: f32 = 0.55;

pub struct MiniWindowView {
    windows: Entity<CallWindows>,
    app: Entity<AppState>,
    hide_hovered: bool,
    _app_subscription: Subscription,
    _media_subscription: Option<Subscription>,
}

impl MiniWindowView {
    pub fn new(windows: Entity<CallWindows>, cx: &mut Context<Self>) -> Self {
        let app = windows.read(cx).app().clone();
        let app_subscription = cx.observe(&app, |_, _, cx| cx.notify());
        let media_subscription = app
            .read(cx)
            .call_media
            .clone()
            .map(|media| cx.observe(&media, |_, _, cx| cx.notify()));
        MiniWindowView {
            windows,
            app,
            hide_hovered: false,
            _app_subscription: app_subscription,
            _media_subscription: media_subscription,
        }
    }
}

pub fn speaker_tile(model: &CallModel) -> Option<&Tile> {
    let present: Vec<&Tile> = model
        .visible_tiles()
        .into_iter()
        .filter(|tile| tile.state == TileState::Present)
        .collect();
    let focused = model
        .focus()
        .filter(|focus| !focus.own)
        .and_then(|focus| present.iter().find(|tile| tile.mri == focus.mri).copied());
    focused
        .or_else(|| {
            present
                .iter()
                .find(|tile| model.tile_speaking(tile))
                .copied()
        })
        .or_else(|| present.first().copied())
}

pub(super) fn chip(id: &'static str, text: String) -> Stateful<Div> {
    tinted_chip(id, text, hsla(0., 0., 0., CHIP_BACKGROUND))
}

pub(super) fn tinted_chip(id: &'static str, text: String, background: Hsla) -> Stateful<Div> {
    read_text(id, text)
        .max_w(px(180.))
        .truncate()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(background)
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::white())
}

fn cover(image: std::sync::Arc<RenderImage>) -> Img {
    super::call_view::picture_filling(image).object_fit(ObjectFit::Cover)
}

fn speaker_video(
    state: &AppState,
    model: &CallModel,
    tile: &Tile,
    now: Instant,
) -> Option<std::sync::Arc<RenderImage>> {
    let call = state.call.as_ref()?;
    (!tile.on_hold && (tile.has_video || model.is_one_to_one()))
        .then(|| call.pictures.live(&VideoKey::Person(tile.mri.clone()), now))
        .flatten()
}

pub(super) fn speaker_name_chip(
    state: &AppState,
    model: &CallModel,
    now: Instant,
) -> Option<Stateful<Div>> {
    let tile = speaker_tile(model)?;
    speaker_video(state, model, tile, now)?;
    let name = (state.directory).meeting_name(&tile.mri, &tile.name, tile.renamed, usize::MAX);
    Some(chip("speaker-name", name))
}

pub(super) fn speaker_layer(state: &AppState, model: &CallModel, now: Instant) -> AnyElement {
    if state.call.is_none() {
        return div().into_any_element();
    }
    let Some(tile) = speaker_tile(model) else {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(icon(IconName::Phone, 28., theme::accent_text()))
            .child(
                read_text("call-title", model.title.clone())
                    .max_w_full()
                    .truncate()
                    .text_size(theme::text_label()),
            )
            .into_any_element();
    };
    match speaker_video(state, model, tile, now) {
        Some(image) => cover(image).into_any_element(),
        None => v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(person_avatar(
                &state.directory,
                tile.user_id.as_deref(),
                &tile.name,
                SPEAKER_AVATAR,
            ))
            .child(
                read_text(
                    "speaker-name",
                    (state.directory).meeting_name(&tile.mri, &tile.name, tile.renamed, usize::MAX),
                )
                .max_w_full()
                .truncate()
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD),
            )
            .children(
                model
                    .tile_caption(tile)
                    .map(|text| read_text("speaker-state", text.to_owned()).text_xs()),
            )
            .into_any_element(),
    }
}

pub(super) fn self_view(state: &AppState, model: &CallModel, now: Instant) -> Option<AnyElement> {
    let image = state
        .call
        .as_ref()
        .filter(|_| model.camera_on)
        .and_then(|call| call.pictures.live(&VideoKey::LocalCamera, now))?;
    Some(
        div()
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .w(px(SELF_VIEW_WIDTH))
            .h(px(SELF_VIEW_HEIGHT))
            .overflow_hidden()
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border_strong())
            .child(cover(image))
            .into_any_element(),
    )
}

pub(super) fn speaker_speaking(model: &CallModel) -> bool {
    speaker_tile(model).is_some_and(|tile| model.tile_speaking(tile))
}

pub(super) struct ControlIds {
    pub mute: &'static str,
    pub back: &'static str,
    pub leave: &'static str,
}

pub(super) fn controls_row(
    app: &Entity<AppState>,
    model: &CallModel,
    ids: ControlIds,
    group: &'static str,
    on_back: impl Fn(&mut App) + 'static,
) -> Div {
    h_flex()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(CONTROLS_HEIGHT))
        .gap(px(10.))
        .items_center()
        .justify_center()
        .bg(hsla(0., 0., 0., SHADE_BACKGROUND))
        .opacity(0.)
        .group_hover(group, |controls| controls.opacity(1.))
        .child(mute_button(app, model, ids.mute, CONTROL_SIZE))
        .child(camera_button(app, model).size(px(CONTROL_SIZE)))
        .child(
            round_control(
                ids.back,
                IconName::Maximize2,
                theme::surface_raised(),
                theme::text(),
            )
            .size(px(CONTROL_SIZE))
            .icon_button_named(tr("calls.mini.back_to_call"))
            .on_press(move |_, _, cx| {
                cx.stop_propagation();
                on_back(cx);
            }),
        )
        .child(leave_button(app, model, ids.leave, true))
}

impl Render for MiniWindowView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let Some(call) = state.call.as_ref() else {
            return div().into_any_element();
        };
        let call_id = call.id;
        let expected_app = self.app.entity_id();
        let model = &call.model;
        let now = Instant::now();
        let (status, _) = status_line(model, now);
        let windows_for_back = self.windows.clone();
        let windows_for_hide = self.windows.clone();
        let sharing = self.windows.read(cx).sharing();
        let speaking = speaker_speaking(model);
        let speaker_name = speaker_name_chip(state, model, now);
        let hand = speaker_tile(model).and_then(|tile| RaisedHand::of(model, tile));
        div()
            .id("call-mini-window")
            .group("call-mini-window")
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(WINDOW_RADIUS))
            .bg(theme::surface())
            .border(px(WINDOW_BORDER))
            .border_color(if speaking {
                theme::green()
            } else {
                theme::border_strong()
            })
            .text_color(theme::text())
            .child(speaker_layer(state, model, now))
            .children(
                hand.as_ref()
                    .map(|_| hand_outline(WINDOW_RADIUS - WINDOW_BORDER)),
            )
            .child(
                div()
                    .id("call-mini-window-drag")
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom(px(CONTROLS_HEIGHT))
                    .window_control_area(WindowControlArea::Drag)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child(
                        // The hand comes below, so the call time stays where it is.
                        v_flex()
                            .absolute()
                            .top(px(8.))
                            .left(px(8.))
                            .items_start()
                            .gap(px(6.))
                            .child(chip("call-status", status))
                            .children(hand.map(|hand| hand_badge(&hand, false))),
                    )
                    .children(
                        speaker_name
                            .map(|name| div().absolute().bottom(px(6.)).left(px(8.)).child(name)),
                    )
                    .children(self_view(state, model, now)),
            )
            .child(
                // The control has a hover style of its own, and an element takes only one.
                div()
                    .id("call-mini-window-hide-area")
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .opacity(0.)
                    .group_hover("call-mini-window", |area| area.opacity(1.))
                    .hover(|area| area.opacity(1.))
                    .occlude()
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        if this.hide_hovered != *hovered {
                            this.hide_hovered = *hovered;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        round_control(
                            "call-mini-window-hide",
                            IconName::Close,
                            hsla(0., 0., 0., CHIP_BACKGROUND),
                            theme::white(),
                        )
                        .size(px(HIDE_BUTTON_SIZE))
                        .debug_selector(|| MINI_HIDE_TAG.into())
                        .icon_button_named(tr("calls.mini.hide"))
                        .on_press(move |_, _, cx| {
                            cx.stop_propagation();
                            windows_for_hide.update(cx, |windows, cx| {
                                windows.hide_mini(expected_app, call_id, cx)
                            });
                        }),
                    ),
            )
            .child(
                controls_row(
                    &self.app,
                    model,
                    ControlIds {
                        mute: "call-mini-window-mute",
                        back: "call-mini-window-back",
                        leave: "call-mini-window-leave",
                    },
                    "call-mini-window",
                    move |cx| windows_for_back.update(cx, |windows, cx| windows.return_to_call(cx)),
                )
                .when(self.hide_hovered, |row| row.opacity(1.))
                .when(sharing, |row| {
                    row.child(
                        view_switch_button(
                            &self.windows,
                            "call-mini-window-more-people",
                            IconName::Users,
                            tr("calls.gallery.show_more_people"),
                        )
                        .size(px(CONTROL_SIZE)),
                    )
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::speaker_tile;
    use crate::call::{CallModel, Tile, TileState};

    fn present(mri: &str, name: &str) -> Tile {
        Tile {
            state: TileState::Present,
            ..Tile::invited(mri, name)
        }
    }

    #[test]
    fn speaker_is_the_speaking_tile_before_the_first_one() {
        let mut model = CallModel::test();
        model.tiles = vec![present("8:a", "Ada"), present("8:b", "Bo")];
        assert_eq!(
            speaker_tile(&model).map(|tile| tile.name.as_str()),
            Some("Ada")
        );
        model.speaking_mris = vec!["8:b".to_owned()];
        assert_eq!(
            speaker_tile(&model).map(|tile| tile.name.as_str()),
            Some("Bo")
        );
    }

    #[test]
    fn speaker_is_the_pinned_tile_over_the_speaking_one() {
        let mut model = CallModel::test();
        model.tiles = vec![present("8:a", "Ada"), present("8:b", "Bo")];
        model.speaking_mris = vec!["8:b".to_owned()];
        model.toggle_pin("8:a");
        assert_eq!(
            speaker_tile(&model).map(|tile| tile.name.as_str()),
            Some("Ada")
        );
    }

    #[test]
    fn nobody_present_means_no_speaker() {
        let mut model = CallModel::test();
        model.tiles = vec![Tile::invited("8:a", "Ada")];
        assert!(speaker_tile(&model).is_none());
    }
}

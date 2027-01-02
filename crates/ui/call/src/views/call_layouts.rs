use std::time::Instant;

use app_ui_kit::key_stops::StopScroll;
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_text};
use calling::VideoKey;
use calling::together::{TOGETHER_BOT_MRI, TOGETHER_PANORAMA};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    popover::Popover,
    spinner::Spinner,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_organizer::render_focus_stage;
use super::call_view::{own_tile, person_tile, picture_filling};
use super::rename_self::{edited_mark, spoken_name};
use super::together_seats::seat_layer;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{
    ActiveCall, CallLayout, CallModel, GRID_PADDING, PAGER_HEIGHT, STRIP_GAP, SpeakerSplit,
    StripSplit, TILE_GAP, Tile, TileSize, beside_content, gallery_page, gallery_page_grid,
    measured_stage, own_on_top_width, panorama_size, scene_size, shown_bubbles, speaker_split,
    strip_split,
};
use crate::i18n::{tr, tr_with};
use crate::theme;

const MEASURE_TOLERANCE: f32 = 0.5;
const OVERLAY_INSET: f32 = 16.;
const OWN_ON_TOP_INSET: f32 = 12.;
pub const OWN_ON_TOP_TAG: &str = "shell/islands/main/call-stage/own-on-top";
pub const CONTENT_ASIDE_TAG: &str = "shell/islands/main/call-stage/content-aside";
const CHIP_TOP: f32 = 12.;
const TILE_RADIUS: f32 = 12.;
pub const HIDDEN_LIST_TAG: &str = "shell/islands/main/call-stage/hidden-people";
const HIDDEN_LIST_WIDTH: f32 = 260.;
const HIDDEN_LIST_HEIGHT: f32 = 320.;
const HIDDEN_AVATAR: f32 = 28.;
const STACK_MAX: usize = 3;
const STACK_OVERLAP: f32 = 0.35;
const BUBBLE_WIDTH: f32 = 340.;
const BUBBLE_AVATAR: f32 = 28.;
const BUBBLE_GAP: f32 = 8.;
const BUBBLE_FADE_FROM: f32 = 0.9;
const BUBBLE_BACKGROUND: f32 = 0.72;
const CHIP_BACKGROUND: f32 = 0.6;
pub const GALLERY_PAGER_TAG: &str = "shell/islands/main/call-stage/pager";
const PAGER_BUTTON: f32 = 28.;
const PAGER_ICON: f32 = 16.;

fn measure_stage(call: &ActiveCall) -> impl IntoElement {
    let stage_size = call.stage_size.clone();
    let stage_scale = call.stage_scale.clone();
    let stage_drawn = call.stage_drawn.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            stage_scale.set(window.scale_factor());
            stage_drawn.set(Some(Instant::now()));
            let measured = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let known = stage_size.get();
            if (known.0 - measured.0).abs() > MEASURE_TOLERANCE
                || (known.1 - measured.1).abs() > MEASURE_TOLERANCE
            {
                stage_size.set(measured);
                window.refresh();
            }
        },
    )
    .absolute()
    .size_full()
}

fn dark_chip() -> Div {
    h_flex()
        .h(px(30.))
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .rounded_full()
        .bg(hsla(0., 0., 0., CHIP_BACKGROUND))
        .text_color(theme::white())
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
}

fn without_video_chip(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let count = model.hidden_without_video();
    if !model.view.hide_no_video || count == 0 {
        return None;
    }
    let app = app.clone();
    let without_video = tr_with(
        "calls.layout.without_video",
        &[("count", &count.to_string())],
    );
    Some(
        div()
            .absolute()
            .top(px(CHIP_TOP))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                dark_chip()
                    .id("call-no-video-chip")
                    .cursor_pointer()
                    .hover(|chip| chip.opacity(0.85))
                    .tooltip(|window, cx| {
                        Tooltip::new(tr("calls.layout.show_without_video")).build(window, cx)
                    })
                    .tab_stop_with_ring_inside()
                    .button_named(without_video.clone())
                    .aria_description(tr("calls.layout.show_without_video"))
                    .child(icon(IconName::VideoOff, 15., theme::white()))
                    .child(without_video)
                    .on_press(move |_, _, cx| {
                        app.update(cx, |state, cx| state.toggle_call_hide_no_video(cx))
                    }),
            )
            .into_any_element(),
    )
}

fn show_me_pill(app: &Entity<AppState>, model: &CallModel, bottom: f32) -> Option<AnyElement> {
    if !model.view.hide_me {
        return None;
    }
    let app = app.clone();
    Some(
        div()
            .absolute()
            .right(px(OVERLAY_INSET))
            .bottom(px(bottom))
            .child(
                dark_chip()
                    .id("call-show-me")
                    .cursor_pointer()
                    .hover(|chip| chip.opacity(0.85))
                    .tooltip(|window, cx| {
                        Tooltip::new(tr("calls.layout.show_me")).build(window, cx)
                    })
                    .child(icon(IconName::Eye, 15., theme::white()))
                    .tab_stop_with_ring_inside()
                    .button_named(tr("calls.layout.show_me"))
                    .child(tr("common.you"))
                    .on_press(move |_, _, cx| {
                        app.update(cx, |state, cx| state.set_call_hide_me(false, cx))
                    }),
            )
            .into_any_element(),
    )
}

fn chat_bubbles(
    app: &Entity<AppState>,
    state: &AppState,
    call: &ActiveCall,
    now: Instant,
    stage_width: f32,
    bottom: f32,
) -> Option<AnyElement> {
    if call.chat_open || !call.model.view.chat_bubbles {
        return None;
    }
    let bubbles = shown_bubbles(&call.bubbles, now);
    if bubbles.is_empty() {
        return None;
    }
    let shown = crate::call::BUBBLE_SHOWN;
    let width = (stage_width - 2. * OVERLAY_INSET).clamp(0., BUBBLE_WIDTH);
    Some(
        v_flex()
            .absolute()
            .right(px(OVERLAY_INSET))
            .bottom(px(bottom))
            .items_end()
            .gap(px(BUBBLE_GAP))
            .children(bubbles.into_iter().map(|bubble| {
                let app = app.clone();
                let id = SharedString::from(format!("call-bubble-{}", bubble.id));
                h_flex()
                    .id(id.clone())
                    .button_named(joined([bubble.name.clone(), bubble.text.clone()]))
                    .aria_description(tr("calls.chrome.open_chat"))
                    .max_w(px(width))
                    .pl(px(6.))
                    .pr(px(14.))
                    .py(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .rounded_full()
                    .bg(hsla(0., 0., 0., BUBBLE_BACKGROUND))
                    .text_color(theme::white())
                    .text_size(px(13.))
                    .cursor_pointer()
                    .child(person_avatar(
                        &state.directory,
                        bubble.sender_id.as_deref(),
                        &bubble.name,
                        BUBBLE_AVATAR,
                    ))
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::BOLD)
                                    .child(bubble.name.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(emoji_text(bubble.text.clone())),
                            ),
                    )
                    .on_press(move |_, _, cx| {
                        app.update(cx, |state, cx| {
                            if state.call_chat_thread().is_none() {
                                state.toggle_call_chat(cx);
                            }
                        })
                    })
                    .with_animation(id, Animation::new(shown), |bubble, delta| {
                        let fade =
                            ((delta - BUBBLE_FADE_FROM) / (1. - BUBBLE_FADE_FROM)).clamp(0., 1.);
                        bubble.opacity(1. - fade)
                    })
            }))
            .into_any_element(),
    )
}

fn fullscreen_hint(call: &ActiveCall, now: Instant, bottom: f32) -> Option<AnyElement> {
    call.fullscreen
        .filter(|fullscreen| fullscreen.hint_visible(now))
        .map(|_| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(bottom))
                .flex()
                .justify_center()
                .child(
                    dark_chip()
                        .h(px(32.))
                        .child(read_text("hint", tr("calls.layout.fullscreen_hint"))),
                )
                .into_any_element()
        })
}

fn stacked_avatars(state: &AppState, hidden: &[&Tile], diameter: f32) -> Div {
    let shown: Vec<&&Tile> = hidden.iter().take(STACK_MAX).collect();
    let step = diameter * (1. - STACK_OVERLAP);
    div()
        .relative()
        .h(px(diameter))
        .w(px(diameter + step * (shown.len().saturating_sub(1)) as f32))
        .children(shown.into_iter().enumerate().map(|(index, tile)| {
            div()
                .absolute()
                .top_0()
                .left(px(step * index as f32))
                .rounded_full()
                .bg(theme::row_hover())
                .child(person_avatar(
                    &state.directory,
                    tile.user_id.as_deref(),
                    &tile.name,
                    diameter,
                ))
        }))
}

fn overflow_tile(
    app: &Entity<AppState>,
    state: &AppState,
    size: TileSize,
    hidden: &[&Tile],
) -> AnyElement {
    let people: Vec<Tile> = hidden.iter().copied().cloned().collect();
    let diameter = (size.height * 0.3).clamp(22., 44.);
    let face = v_flex()
        .w(px(size.width))
        .h(px(size.height))
        .items_center()
        .justify_center()
        .gap(px(size.height * 0.06))
        .rounded(px(TILE_RADIUS))
        .bg(theme::row_hover())
        .child(stacked_avatars(state, hidden, diameter))
        .child(
            div()
                .text_size(px((size.height * 0.2).clamp(14., 28.)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted())
                .child(format!("+{}", hidden.len())),
        );
    let app = app.clone();
    Popover::new("call-hidden-popover")
        .accessibility_label(tr("search_page.more_people"))
        .anchor(Anchor::BottomLeft)
        .offset(px(8.))
        .trigger(
            Button::new("call-hidden")
                .accessibility_label(counted(&tr("calls.gallery.show_more_people"), hidden.len()))
                .ghost()
                .p_0()
                .w(px(size.width))
                .h(px(size.height))
                .rounded(px(TILE_RADIUS))
                .child(face),
        )
        .content(move |_, window, cx| {
            let popover = cx.entity().downgrade();
            let scroll =
                window.use_keyed_state("call-hidden-scroll", cx, |_, _| StopScroll::default());
            let scroll = scroll.read(cx).clone();
            let rows = v_flex().gap(px(2.)).children(people.iter().map(|tile| {
                let (mri, name) = (&tile.mri, &tile.name);
                let app_for_click = app.clone();
                let popover = popover.clone();
                let pinned_mri = mri.clone();
                h_flex()
                    .id(SharedString::from(format!("call-hidden-{mri}")))
                    .button_named(joined([
                        spoken_name(name, tile.renamed),
                        tr("calls.organizer.pin_for_me"),
                    ]))
                    .flex_none()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(8.))
                    .tab_stop_with_ring_inside()
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::row_hover()))
                    .child(person_avatar(
                        &app.read(cx).directory,
                        tile.user_id.as_deref(),
                        name,
                        HIDDEN_AVATAR,
                    ))
                    .child(div().min_w_0().truncate().child(name.clone()))
                    .children(tile.renamed.then(|| edited_mark(theme::text_muted())))
                    .on_press(move |_, window, cx| {
                        app_for_click
                            .update(cx, |state, cx| state.toggle_call_pin(&pinned_mri, cx));
                        popover
                            .update(cx, |state, cx| state.dismiss(window, cx))
                            .ok();
                    })
            }));
            div()
                .id("call-hidden-list")
                .debug_selector(|| HIDDEN_LIST_TAG.into())
                .w(px(HIDDEN_LIST_WIDTH))
                .max_h(px(HIDDEN_LIST_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&scroll.handle)
                .child(scroll.content(rows))
        })
        .into_any_element()
}

fn own_slot(model: &CallModel, shown: &[&Tile]) -> usize {
    match model.own_hand {
        None => shown.len(),
        Some(rank) => shown
            .iter()
            .filter(|tile| tile.hand.is_some_and(|other| other < rank))
            .count(),
    }
}

fn rows_of(cells: Vec<AnyElement>, columns: usize, gap: f32) -> Vec<Div> {
    let mut rows = Vec::new();
    let mut remaining = cells.into_iter();
    loop {
        let row: Vec<AnyElement> = remaining.by_ref().take(columns).collect();
        if row.is_empty() {
            return rows;
        }
        rows.push(h_flex().gap(px(gap)).justify_center().children(row));
    }
}

fn pager_button(
    app: &Entity<AppState>,
    id: &'static str,
    glyph: IconName,
    tooltip: String,
    forward: bool,
    enabled: bool,
) -> AnyElement {
    let app = app.clone();
    let color = if enabled {
        theme::text()
    } else {
        theme::text_faint()
    };
    div()
        .id(id)
        .size(px(PAGER_BUTTON))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .tab_stop_with_ring_inside()
        // At the last page the button keeps the keyboard it has.
        .tab_stop(enabled)
        .button_named(tooltip.clone())
        .aria_disabled(!enabled)
        .child(icon(glyph, PAGER_ICON, color))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::row_hover()))
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_press(move |_, _, cx| {
                    app.update(cx, |state, cx| state.turn_call_gallery_page(forward, cx));
                })
        })
        .into_any_element()
}

fn gallery_pager(app: &Entity<AppState>, page: usize, pages: usize) -> AnyElement {
    let position = format!("{} / {}", page + 1, pages);
    h_flex()
        .debug_selector(|| GALLERY_PAGER_TAG.into())
        .h(px(PAGER_HEIGHT))
        .px(px(2.))
        .gap(px(4.))
        .items_center()
        .rounded_full()
        .bg(theme::row_hover())
        .child(pager_button(
            app,
            "call-gallery-previous",
            IconName::ChevronLeft,
            tr("calls.layout.previous_page"),
            false,
            page > 0,
        ))
        .child(
            div()
                .id("call-gallery-page")
                .text_reading(position.clone())
                .min_w(px(40.))
                .text_center()
                .text_size(px(12.))
                .text_color(theme::text_soft())
                .child(position),
        )
        .child(pager_button(
            app,
            "call-gallery-next",
            IconName::ChevronRight,
            tr("calls.layout.next_page"),
            true,
            page + 1 < pages,
        ))
        .into_any_element()
}

/// From the stage's right and bottom edge, so that the small picture lies in the corner of the
/// other person's.
fn own_on_top_insets(stage: (f32, f32), other: TileSize) -> (f32, f32) {
    (
        (stage.0 - other.width) / 2. + OWN_ON_TOP_INSET,
        (stage.1 - other.height) / 2. + OWN_ON_TOP_INSET,
    )
}

fn gallery_body(
    app: &Entity<AppState>,
    state: &AppState,
    model: &CallModel,
    now: Instant,
    stage: (f32, f32),
) -> AnyElement {
    let page = gallery_page(model);
    let paged = page.pages > 1;
    let grid = gallery_page_grid(&page, stage);
    let size = TileSize::sixteen_by_nine(grid.tile_width.floor());
    let mut tiles: Vec<AnyElement> = page
        .tiles
        .iter()
        .map(|tile| person_tile(app, state, model, tile, size, now))
        .collect();
    if page.own {
        tiles.insert(
            own_slot(model, &page.tiles),
            own_tile(app, state, model, size, now),
        );
    }
    let own_on_top = page.own_on_top.then(|| {
        let (right, bottom) = own_on_top_insets(stage, size);
        let size = TileSize::sixteen_by_nine(own_on_top_width(stage));
        div()
            .absolute()
            .right(px(right))
            .bottom(px(bottom))
            .debug_selector(|| OWN_ON_TOP_TAG.into())
            .rounded(px(TILE_RADIUS))
            .shadow_lg()
            .child(own_tile(app, state, model, size, now))
    });
    v_flex()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .gap(px(TILE_GAP))
        .children(rows_of(tiles, grid.columns, TILE_GAP))
        .when(paged, |body| {
            body.child(gallery_pager(app, page.page, page.pages))
        })
        .children(own_on_top)
        .into_any_element()
}

fn speaker_body(
    app: &Entity<AppState>,
    state: &AppState,
    model: &CallModel,
    now: Instant,
    stage: (f32, f32),
) -> AnyElement {
    let split = speaker_split(model, stage);
    let size = TileSize::sixteen_by_nine(split.tile_width());
    let focus_size = split.focus_size(stage);
    let SpeakerSplit {
        focus,
        others,
        own_cells,
        plan,
    } = split;
    let main = focus
        .as_ref()
        .and_then(|focus| render_focus_stage(app, state, focus, focus_size, now));
    let shown = &others[..plan.overflow.shown];
    let mut tiles: Vec<AnyElement> = shown
        .iter()
        .map(|tile| person_tile(app, state, model, tile, size, now))
        .collect();
    if own_cells > 0 {
        tiles.insert(
            own_slot(model, shown),
            own_tile(app, state, model, size, now),
        );
    }
    if plan.overflow.hidden > 0 {
        tiles.push(overflow_tile(
            app,
            state,
            size,
            &others[plan.overflow.shown..],
        ));
    }
    v_flex()
        .absolute()
        .inset_0()
        .p(px(GRID_PADDING))
        .gap(px(TILE_GAP))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .children(main),
        )
        .when(!tiles.is_empty(), |column| {
            column.child(
                h_flex()
                    .id("call-filmstrip")
                    .flex_none()
                    .w_full()
                    .gap(px(TILE_GAP))
                    .justify_center()
                    .children(tiles),
            )
        })
        .into_any_element()
}

fn people_strip(
    app: &Entity<AppState>,
    state: &AppState,
    model: &CallModel,
    now: Instant,
    split: StripSplit<'_>,
) -> Stateful<Div> {
    let StripSplit {
        others,
        plan,
        side_columns,
    } = split;
    let size = TileSize::sixteen_by_nine(plan.tile_width);
    let shown = &others[..plan.overflow.shown];
    let mut cells: Vec<AnyElement> = shown
        .iter()
        .map(|remote| {
            let tile = person_tile(app, state, model, remote, size, now);
            let app = app.clone();
            div()
                .id(SharedString::from(format!("call-strip-{}", remote.mri)))
                .flex_none()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| state.set_call_content_aside(true, cx))
                })
                .child(tile)
                .into_any_element()
        })
        .collect();
    if model.own_cells() > 0 {
        let own_index = model.own_cell_index(cells.len());
        cells.insert(own_index, own_tile(app, state, model, size, now));
    }
    if plan.overflow.hidden > 0 {
        cells.push(overflow_tile(
            app,
            state,
            size,
            &others[plan.overflow.shown..],
        ));
    }
    let strip = match side_columns {
        Some(columns) => v_flex()
            .h_full()
            .children(rows_of(cells, columns, STRIP_GAP)),
        None => h_flex().w_full().children(cells),
    };
    strip
        .id("call-strip")
        .debug_selector(|| "shell/islands/main/call-stage/share-strip".into())
        .flex_none()
        .justify_center()
        .gap(px(STRIP_GAP))
}

fn share_body(
    app: &Entity<AppState>,
    state: &AppState,
    model: &CallModel,
    now: Instant,
    share: AnyElement,
    layout: CallLayout,
    stage: (f32, f32),
) -> AnyElement {
    let split = (layout != CallLayout::Content).then(|| strip_split(model, stage));
    let beside = (split.as_ref()).is_some_and(|split| split.side_columns.is_some());
    let strip = split.map(|split| people_strip(app, state, model, now, split));
    let body = if beside {
        h_flex()
            .child(h_flex().flex_1().min_w_0().h_full().child(share))
            .children(strip)
    } else {
        v_flex()
            .children(strip)
            .child(h_flex().flex_1().min_h_0().w_full().child(share))
    };
    body.id("call-share-body")
        .absolute()
        .inset_0()
        .p(px(GRID_PADDING))
        .gap(px(STRIP_GAP))
        .into_any_element()
}

/// The shared content small on top, the people below it in the gallery or with their speaker.
fn content_aside_body(
    app: &Entity<AppState>,
    share: AnyElement,
    people: AnyElement,
    stage: (f32, f32),
) -> AnyElement {
    let (width, height) = beside_content(stage).content;
    let app = app.clone();
    v_flex()
        .absolute()
        .inset_0()
        .pt(px(GRID_PADDING))
        .child(
            h_flex().flex_none().w_full().justify_center().child(
                h_flex()
                    .relative()
                    .debug_selector(|| CONTENT_ASIDE_TAG.into())
                    .w(px(width))
                    .h(px(height))
                    .child(share)
                    .child(
                        div()
                            .id("call-content-back")
                            .text_color(theme::accent())
                            .absolute()
                            .inset_0()
                            .occlude()
                            .cursor_pointer()
                            .tab_stop_with_ring_inside()
                            .button_named(tr("calls.stage.shared_content"))
                            .on_press(move |_, _, cx| {
                                app.update(cx, |state, cx| state.set_call_content_aside(false, cx))
                            }),
                    ),
            ),
        )
        .child(div().relative().flex_1().min_h_0().w_full().child(people))
        .into_any_element()
}

fn together_picture(
    state: &AppState,
    call: &ActiveCall,
    now: Instant,
    size: (f32, f32),
    wide: bool,
) -> AnyElement {
    let sender = if wide {
        TOGETHER_PANORAMA
    } else {
        TOGETHER_BOT_MRI
    };
    let key = VideoKey::Person(sender.to_owned());
    let seats = &call.model.together.seats;
    let seats = if wide { &seats.panorama } else { &seats.scene };
    let picture = match call.pictures.live(&key, now) {
        Some(image) => picture_filling(image)
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => Spinner::new().into_any_element(),
    };
    let seated = call.pictures.live(&key, now).is_some();
    h_flex()
        .id("call-together")
        .debug_selector(|| "call-together".into())
        .group_named(tr("calls.together.title"))
        .relative()
        .flex_none()
        .w(px(size.0))
        .h(px(size.1))
        .items_center()
        .justify_center()
        .child(picture)
        .when(seated, |scene| {
            scene.child(seat_layer(state, &call.model, seats, size, wide, now))
        })
        .into_any_element()
}

fn together_body(
    state: &AppState,
    call: &ActiveCall,
    now: Instant,
    place: (f32, f32),
) -> AnyElement {
    h_flex()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .child(together_picture(state, call, now, scene_size(place), false))
        .into_any_element()
}

/// The shared content below the wide picture of the scene.
fn share_with_panorama(
    state: &AppState,
    call: &ActiveCall,
    now: Instant,
    share: AnyElement,
    stage: (f32, f32),
) -> AnyElement {
    v_flex()
        .id("call-share-body")
        .absolute()
        .inset_0()
        .p(px(GRID_PADDING))
        .gap(px(STRIP_GAP))
        .items_center()
        .child(together_picture(
            state,
            call,
            now,
            panorama_size(stage),
            true,
        ))
        .child(h_flex().flex_1().min_h_0().w_full().child(share))
        .into_any_element()
}

pub(super) fn stage_region(
    app: &Entity<AppState>,
    state: &AppState,
    call: &ActiveCall,
    now: Instant,
    hold: Option<AnyElement>,
    share_stage: Option<AnyElement>,
) -> AnyElement {
    let model = &call.model;
    let layout = model.effective_layout();
    let stage = measured_stage(call);
    let aside = model.content_is_aside() && share_stage.is_some();
    let people_stage = if aside {
        beside_content(stage).people
    } else {
        stage
    };
    let page = gallery_page(model);
    let own_on_top = hold.is_none()
        && (share_stage.is_none() || aside)
        && layout == CallLayout::Gallery
        && page.own_on_top;
    let bubbles_bottom = if own_on_top {
        let other =
            TileSize::sixteen_by_nine(gallery_page_grid(&page, people_stage).tile_width.floor());
        let own = TileSize::sixteen_by_nine(own_on_top_width(people_stage));
        own_on_top_insets(people_stage, other).1 + own.height + BUBBLE_GAP
    } else {
        OVERLAY_INSET
    };
    let shows_people = hold.is_none()
        && layout != CallLayout::Together
        && !(share_stage.is_some() && layout == CallLayout::Content);
    let body = match (hold, share_stage) {
        (Some(hold), _) => v_flex().absolute().inset_0().child(hold).into_any_element(),
        (None, Some(share)) if !aside && layout == CallLayout::Together => {
            share_with_panorama(state, call, now, share, stage)
        }
        (None, Some(share)) if !aside => share_body(app, state, model, now, share, layout, stage),
        (None, share) => {
            let people = match layout {
                CallLayout::Speaker => speaker_body(app, state, model, now, people_stage),
                CallLayout::Together => together_body(state, call, now, people_stage),
                _ => gallery_body(app, state, model, now, people_stage),
            };
            match share {
                Some(share) => content_aside_body(app, share, people, stage),
                None => people,
            }
        }
    };
    div()
        .relative()
        .debug_selector(|| "shell/islands/main/call-stage".into())
        .flex_1()
        .min_h_0()
        .w_full()
        .child(measure_stage(call))
        .child(body)
        .children(
            without_video_chip(app, model)
                .filter(|_| shows_people)
                .into_iter()
                .chain(show_me_pill(app, model, OVERLAY_INSET).filter(|_| shows_people))
                .chain(chat_bubbles(app, state, call, now, stage.0, bubbles_bottom))
                .chain(fullscreen_hint(call, now, OVERLAY_INSET)),
        )
        .into_any_element()
}

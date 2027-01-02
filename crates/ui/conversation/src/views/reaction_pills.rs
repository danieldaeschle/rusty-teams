use crate::views::image_memory::bounded;
use std::rc::Rc;

use app_ui_kit::list_cursor::opens_a_menu;
use app_ui_kit::spoken::SpokenControl as _;
use chrono::Local;
use gpui_kit::base::GlobalState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::{person_avatar, person_avatar_filling};
use super::reaction_picker::PickHandler;
use super::spoken;
use crate::data::Directory;
use crate::emoticons::{picture, reaction_label};
use crate::reaction_model::{
    ReactionEntry, ReactionTab, Reactor, chip_tooltip, reaction_entries, reaction_tabs,
    reaction_time_label, shows_faces,
};
use crate::rows::{ReactionChip, custom_emoji_image};
use crate::theme::{self, ElevatedSurface as _};

pub const PILL_HEIGHT: f32 = 24.;
const PILL_EMOJI_SIZE: f32 = 14.;
const TAB_EMOJI_SIZE: f32 = 12.5;
const ENTRY_EMOJI_SIZE: f32 = 17.;
const PILL_TEXT_SIZE: f32 = 12.;
const PILL_GAP: f32 = 3.;
const MINE_TINT: f32 = 0.35;
const FACE_SIZE: f32 = 18.;
const FACE_RING: f32 = 1.;
const FACE_OVERLAP: f32 = 6.;
const POPOVER_WIDTH: f32 = 290.;
const POPOVER_MAX_HEIGHT: f32 = 320.;
const POPOVER_GAP: f32 = 4.;
const TAB_HEIGHT: f32 = 26.;
const ENTRY_HEIGHT: f32 = 48.;
const ENTRY_AVATAR_SIZE: f32 = 32.;

type OpenReaction = Rc<dyn Fn(&str, &mut App)>;
type SelectTab = Rc<dyn Fn(Option<String>, &mut App)>;

#[derive(Clone)]
pub struct ReactionPopover {
    pub anchor_glyph: String,
    pub tab: Option<String>,
}

#[derive(Clone)]
pub struct ReactionControls {
    pub open: OpenReaction,
    pub select_tab: SelectTab,
    pub close: Rc<dyn Fn(&mut App)>,
    pub popover: Option<ReactionPopover>,
}

fn face(position: usize, reactor: &Reactor, ring: Hsla, directory: &Directory) -> Div {
    let step = FACE_SIZE + 2. * FACE_RING - FACE_OVERLAP;
    div()
        .absolute()
        .top_0()
        .left(px(position as f32 * step))
        .size(px(FACE_SIZE + 2. * FACE_RING))
        .p(px(FACE_RING))
        .rounded_full()
        .bg(ring)
        .child(person_avatar_filling(
            directory,
            reactor.user_id.as_deref(),
            &reactor.display_name(),
            FACE_SIZE,
        ))
}

fn faces_width(count: usize) -> f32 {
    let diameter = FACE_SIZE + 2. * FACE_RING;
    diameter + count.saturating_sub(1) as f32 * (diameter - FACE_OVERLAP)
}

fn reaction_emoji(glyph: &str, label: &str, size: f32, directory: &Directory) -> AnyElement {
    let Some(image) = custom_emoji_image(glyph) else {
        return reaction_label(label, size).into_any_element();
    };
    match directory.image(&image.url) {
        Some(entry) => img(bounded(entry.path.clone()))
            .id(ElementId::Name(
                format!("reaction-emoji-{}", image.id).into(),
            ))
            .size(px(size))
            .object_fit(ObjectFit::Contain)
            .flex_none()
            // A file that is in and cannot be read.
            .with_fallback({
                let name = image.alt.clone().unwrap_or_default();
                move || emoji_name(name.clone())
            })
            .into_any_element(),
        None if directory.image_failed(&image.url) => div()
            .child(image.alt.unwrap_or_default())
            .into_any_element(),
        None => div().size(px(size)).flex_none().into_any_element(),
    }
}

fn emoji_name(name: String) -> AnyElement {
    div()
        .w_full()
        .truncate()
        .text_size(theme::text_caption())
        .child(name)
        .into_any_element()
}

/// A reaction in the message bar or a customize slot: the picture of an org emoji, its name when
/// that failed, or the emoji.
pub(super) fn quick_reaction(glyph: &str, size: f32, directory: &Directory) -> AnyElement {
    match chatsvc::custom_emoji(glyph) {
        Some(emoji) if directory.image_failed(&emoji.image_url()) => {
            emoji_name(emoji.name.to_owned())
        }
        Some(_) => reaction_emoji(glyph, glyph, size, directory),
        None => picture(glyph, size).into_any_element(),
    }
}

fn pill_content(chip: &ReactionChip, background: Hsla, directory: &Directory) -> Div {
    let content = h_flex().items_center().child(reaction_emoji(
        &chip.glyph(),
        &chip.label,
        PILL_EMOJI_SIZE,
        directory,
    ));
    if shows_faces(chip.reactors.len()) {
        content.child(
            div()
                .relative()
                .flex_none()
                .ml(px(PILL_GAP - FACE_RING))
                .w(px(faces_width(chip.reactors.len())))
                .h(px(FACE_SIZE + 2. * FACE_RING))
                .children(
                    chip.reactors
                        .iter()
                        .enumerate()
                        .map(|(position, reactor)| face(position, reactor, background, directory)),
                ),
        )
    } else {
        content.gap(px(PILL_GAP)).child(chip.count.to_string())
    }
}

fn pill(
    chip: &ReactionChip,
    own: bool,
    directory: &Directory,
    react: Option<PickHandler>,
    controls: Option<&ReactionControls>,
) -> Stateful<Div> {
    let (background, foreground) = if chip.mine {
        let surface = if own {
            theme::bubble_own()
        } else {
            theme::bubble_other()
        };
        (
            surface.blend(theme::accent().opacity(MINE_TINT)),
            theme::text(),
        )
    } else if own {
        (theme::reaction_on_own(), theme::text_soft())
    } else {
        (theme::border_strong(), theme::text_soft())
    };
    let glyph = chip.click_glyph.clone();
    let tooltip_text = chip_tooltip(chip);
    let (spoken, pressed) = (spoken::reaction_label(chip), chip.mine);
    let toggle = controls.map(|controls| {
        let is_open = controls
            .popover
            .as_ref()
            .is_some_and(|state| state.anchor_glyph == chip.glyph());
        (
            controls.open.clone(),
            controls.close.clone(),
            chip.glyph(),
            is_open,
        )
    });
    h_flex()
        .id(ElementId::Name(
            format!("reaction-{}", chip.reaction_type).into(),
        ))
        .h(px(PILL_HEIGHT))
        .flex_none()
        .pl(px(5.))
        .pr(px(if shows_faces(chip.reactors.len()) {
            2.
        } else {
            8.
        }))
        .items_center()
        .rounded(px(PILL_HEIGHT / 2.))
        .bg(background)
        .text_size(px(PILL_TEXT_SIZE))
        .line_height(px(PILL_HEIGHT))
        .text_color(foreground)
        .child(pill_content(chip, background, directory))
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .when_some(toggle, |pill, (open, close, glyph, is_open)| {
            let show_or_hide = Rc::new(move |cx: &mut App| {
                cx.stop_propagation();
                match is_open {
                    true => close(cx),
                    false => open(&glyph, cx),
                }
            });
            let on_key = show_or_hide.clone();
            pill.on_mouse_down(MouseButton::Right, move |_, _, cx| show_or_hide(cx))
                .on_key_down(move |event, window, cx| {
                    if opens_a_menu(&event.keystroke) && !window.key_is_held() {
                        on_key(cx);
                    }
                })
        })
        .when_some(react, |pill, react| {
            pill.cursor_pointer()
                .button_named(spoken)
                .aria_toggled(pressed.into())
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    GlobalState::suppress_text_selection(cx)
                })
                .on_press(move |_, window, cx| {
                    cx.stop_propagation();
                    react(&glyph, window, cx);
                })
        })
}

fn tab_button(
    tab: &ReactionTab,
    active: bool,
    select_tab: SelectTab,
    directory: &Directory,
) -> Stateful<Div> {
    let glyph = tab.glyph.clone();
    h_flex()
        .id(ElementId::Name(
            format!("reaction-tab-{}", glyph.as_deref().unwrap_or("all")).into(),
        ))
        .h(px(TAB_HEIGHT))
        .px(px(12.))
        .gap(px(4.))
        .items_center()
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(theme::text_small())
        .text_color(if active {
            theme::text()
        } else {
            theme::text_muted()
        })
        .when(active, |button| button.bg(theme::popup_hover()))
        .child(match &tab.glyph {
            Some(glyph) => reaction_emoji(glyph, &tab.label, TAB_EMOJI_SIZE, directory),
            None => tab.label.clone().into_any_element(),
        })
        .child(tab.count.to_string())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            select_tab(glyph.clone(), cx);
        })
}

fn entry_row(entry: &ReactionEntry, directory: &Directory) -> Div {
    h_flex()
        .h(px(ENTRY_HEIGHT))
        .flex_none()
        .px(px(8.))
        .gap(px(8.))
        .items_center()
        .child(person_avatar(
            directory,
            entry.reactor.user_id.as_deref(),
            &entry.reactor.display_name(),
            ENTRY_AVATAR_SIZE,
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .truncate()
                        .child(entry.reactor.display_name()),
                )
                .children(
                    entry
                        .reactor
                        .created_at
                        .map(|time| reaction_time_label(time, &Local::now()))
                        .map(|time| {
                            div()
                                .text_size(theme::text_caption())
                                .text_color(theme::text_muted())
                                .child(time)
                        }),
                ),
        )
        .child(reaction_emoji(
            &entry.glyph,
            &entry.label,
            ENTRY_EMOJI_SIZE,
            directory,
        ))
}

fn popover(
    chips: &[ReactionChip],
    selected: Option<&str>,
    directory: &Directory,
    controls: &ReactionControls,
) -> AnyElement {
    let selected = selected.filter(|glyph| chips.iter().any(|chip| chip.glyph() == *glyph));
    let tabs = reaction_tabs(chips);
    let entries = reaction_entries(chips, selected);
    let close = controls.close.clone();
    let panel = v_flex()
        .id("reaction-popover")
        .debug_selector(|| "reaction-popover".into())
        .w(px(POPOVER_WIDTH))
        .p(px(6.))
        .gap(px(4.))
        .rounded(px(10.))
        .flyout_surface()
        .occlude()
        .on_mouse_down_out(move |_, _, cx| close(cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            GlobalState::suppress_text_selection(cx);
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .when(!tabs.is_empty(), |panel| {
            panel.child(h_flex().gap(px(2.)).children(tabs.iter().map(|tab| {
                tab_button(
                    tab,
                    tab.glyph.as_deref() == selected,
                    controls.select_tab.clone(),
                    directory,
                )
            })))
        })
        .child(
            v_flex()
                .id("reaction-popover-entries")
                .max_h(px(POPOVER_MAX_HEIGHT))
                .overflow_y_scrollbar()
                .children(entries.iter().map(|entry| entry_row(entry, directory))),
        );
    deferred(
        anchored()
            .anchor(Anchor::TopLeft)
            .offset(point(px(0.), px(PILL_HEIGHT + POPOVER_GAP)))
            .snap_to_window_with_margin(px(8.))
            .child(panel),
    )
    .with_priority(2)
    .into_any_element()
}

pub fn reaction_pills(
    chips: &[ReactionChip],
    own: bool,
    directory: &Directory,
    react: Option<PickHandler>,
    controls: Option<&ReactionControls>,
) -> Div {
    h_flex()
        .gap(px(4.))
        .flex_wrap()
        .children(chips.iter().map(|chip| {
            let open_here = controls
                .and_then(|controls| controls.popover.as_ref().map(|state| (controls, state)))
                .filter(|(_, state)| state.anchor_glyph == chip.glyph());
            div()
                .relative()
                .flex_none()
                .child(pill(chip, own, directory, react.clone(), controls))
                .when_some(open_here, |wrapper, (controls, state)| {
                    wrapper.child(popover(chips, state.tab.as_deref(), directory, controls))
                })
        }))
}

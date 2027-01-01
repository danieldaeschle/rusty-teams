use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use app_ui_kit::spoken::{SpokenControl as _, counted, joined};
use calling::{DeviceEntry, MicSettings, MicStatus, Reaction, ShareKind, VideoKey};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    popover::Popover,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_apps::{app_panel, apps_button};
use super::call_banner::{
    banner_buttons, banner_text, call_banner, language_banner, lower_hand_banner,
    meeting_end_banner, rename_banner, role_banner, speaker_banner, spotlight_banner,
};
use super::call_breakout::breakout_button;
use super::call_control_fold::{
    Foldable, FoldedControls, TITLE_RESERVE, fixed_controls_width, folded_for_width, in_more_menu,
    leave_width, reaction_text,
};
use super::call_extras::{
    alone_overlay, consent_overlay, consult_banner, held_meeting_banner, hold_panel,
    recording_chip, return_button, room_chip, whiteboard_stage,
};
use super::call_health::{health_banner, health_indicator};
use super::call_layouts::stage_region;
use super::call_meeting_info::meeting_info_panel;
use super::call_mic_meter::{MicLevelMeter, mic_level_item};
use super::call_organizer::{
    camera_menu_button, captions_hint_chip, captions_overlay, lobby_banner, more_button, pin_chip,
    spotlight_chip, tile_words, with_tile_menu,
};
use super::call_people::{
    PeopleSearch, lock_banner, lock_chip, options_dialog, people_button, people_panel,
};
use super::call_share_prompt::{ShareStart, start_share};
use super::call_speaker::{SpeakerVolume, speaker_volume_item};
use super::call_stage::{StageMode, popped_placeholder, render_stage};
use super::call_timer::meeting_timer_line;
use super::call_toolbar::{
    GROUP_GAP, LEAVE_HEIGHT, SPLIT_CHEVRON_WIDTH, TOOL_GAP, dimmed_tool, group_divider, more_for,
    on_tool_click, split_chevron, tool_face, tool_trigger, unusable_tool,
};
use super::call_view_menu::{menu_switch, switch_item, view_button};
use super::camera_menu::{CameraMenu, MENU_WIDTH};
use super::confirm_meeting_action::{MeetingAction, confirm_meeting_action};
use super::hand_badge::{RaisedHand, hand_badge, hand_outline};
use super::interpretation::interpretation_banner;
use super::rename_self::{edited_mark, own_name, spoken_name};
use super::share_camera::{self, share_camera_page};
use super::share_panel::share_panel;
use super::shortcuts::{PUSH_TO_TALK_LABEL, keys_for_label};
use super::title_bar::TITLE_BAR_HEIGHT;
use super::widgets::{Corner, corner_badge, count_badge, icon};
use crate::app_state::AppState;
use crate::call::REACTION_SHOWN;
use crate::call::TileSize;
use crate::call::device_name::device_name;
use crate::call::side_panel::{
    dragged_side_panel_width, side_panel_resizable, side_panel_width, side_panels_inline,
};
use crate::call::{ActiveCall, CallKind, CallModel, Tile, TileState};
use crate::emoticons::emoji_presentation;
use crate::i18n::{tr, tr_args, tr_with};
use crate::rows::reaction_glyph as chat_reaction_glyph;
use crate::theme;
use app_ui_kit::layout::ISLAND_GAP;

pub(super) const HEADER_HEIGHT: f32 = 60.;
const RING_WIDTH: f32 = 3.;
const RING_GAP: f32 = 4.;
pub(super) const CONTROL_SIZE: f32 = 44.;
const CONTROL_ICON: f32 = 20.;
const SHARE_MENU_WIDTH: f32 = 360.;
const BLINK_HALF_PERIOD: Duration = Duration::from_millis(500);
const BLINK_DIMMED_OPACITY: f32 = 0.45;
pub(super) const DISABLED_OPACITY: f32 = 0.4;
const TILE_RADIUS: f32 = 12.;
/// Around a video while its person speaks.
const VIDEO_BORDER: f32 = 2.;
const NAME_PLATE_BACKGROUND: f32 = 0.6;
const COMPACT_PLATE_BELOW: f32 = 200.;
/// The badge row (8 + 24 px) above a compact name plate (22 + 4 px), 4 px apart, rounded up for
/// the plate's text. A shorter tile carries its badges inside the name plate.
const BADGES_ABOVE_PLATE_MIN: f32 = 64.;
/// The same for two lines of small badges: 4 + 34 px, and the plate, inside a video's border.
const BADGE_LINES_ABOVE_PLATE_MIN: f32 = 72.;
/// In a narrower tile the badge of a raised hand would reach the avatar.
const HAND_BADGE_MIN_WIDTH: f32 = 160.;
/// The same with spotlight or pin beside it, whose words are long in some languages.
const HAND_AND_CHIPS_MIN_WIDTH: f32 = 360.;
const TILE_BADGES: &str = "call/tile/badges";
const NAME_PLATE: &str = "call/name-plate";
const NAME_PLATE_NAME: &str = "call/name-plate/name";
const NAME_PLATE_CAPTION: &str = "call/name-plate/caption";
/// Gap between an avatar and the name below it.
const AVATAR_NAME_GAP: f32 = 12.;
/// One line of the 14 px name below an avatar, and of the 12 px caption with its 2 px gap, at
/// GPUI's default line height of 1.618.
const NAME_LINE: f32 = 23.;
const CAPTION_LINE: f32 = 22.;
/// A longer title leaves the buttons their place in the same line.
const SHARING_TITLE_MAX_WIDTH: f32 = 660.;
pub const SHARING_BANNER_TAG: &str = "shell/islands/main/call-banners/sharing";
pub const SHARING_STOP_TAG: &str = "shell/islands/main/call-banners/sharing/stop";
pub const CHAT_PANEL_TAG: &str = "shell/islands/main/call-chat-panel";
/// A header menu keeps at least this much height for its rows in a very short window.
const HEADER_MENU_FLOOR_HEIGHT: f32 = 200.;
/// Space a header menu leaves free: the call header above it and a margin below.
const HEADER_MENU_RESERVED_HEIGHT: f32 = HEADER_HEIGHT + 24.;
/// Outside full screen the title bar and the island padding sit around the header too.
const HEADER_MENU_WINDOW_CHROME: f32 = TITLE_BAR_HEIGHT + 2. * ISLAND_GAP;
pub const SIDE_PANEL_HANDLE_TAG: &str = "shell/islands/main/call-side-panel-handle";
const HEADER_END_PADDING: f32 = 8.;
const HEADER_START_PADDING: f32 = 20.;
const HEADER_GAP: f32 = 12.;
/// Width per character of the "Return to main meeting" label, rounded up
/// from the widest shipped translation (French, about 7.3 px at 14 px).
const RETURN_MAIN_CHAR_WIDTH: f32 = 8.;
/// The button's padding and border around its label.
const RETURN_MAIN_PADDING: f32 = 24.;
const FOCUS_RING_ROOM: f32 = 4.;
const LEAVE_RADIUS: f32 = 6.;
const CHAT_HEADER_HEIGHT: f32 = 48.;
const REACTION_RISE: f32 = 24.;
const REACTION_FADE_FROM: f32 = 0.75;
const REACTION_CELL: f32 = 40.;
const PUSH_TO_TALK_TOP: f32 = 12.;

/// The glyph drawn for a call reaction, with emoji presentation for the heart.
pub fn reaction_glyph(reaction: &Reaction) -> String {
    match reaction {
        Reaction::Applause => "\u{1F44F}".to_owned(),
        other => expanded_reaction_glyph(other.name()).map_or_else(
            || emoji_presentation(&chat_reaction_glyph(other.name())),
            str::to_owned,
        ),
    }
}

/// The reactions under "More reactions" in Teams that go by another name in chats.
fn expanded_reaction_glyph(name: &str) -> Option<&'static str> {
    Some(match name {
        "celebrate" => "\u{1F389}",
        "hundred" => "\u{1F4AF}",
        "fire" => "\u{1F525}",
        "starstruck" => "\u{1F929}",
        "rocket" => "\u{1F680}",
        "handshake" => "\u{1F91D}",
        "okay" => "\u{1F44C}",
        "wave" => "\u{1F44B}",
        "mindblown" => "\u{1F92F}",
        "thinking" => "\u{1F914}",
        "confused" => "\u{1F615}",
        "no" => "\u{1F645}",
        "sad" => "\u{1F622}",
        "luck" => "\u{1F91E}",
        "coffee" => "\u{2615}",
        _ => return None,
    })
}

fn is_emoji_glyph(glyph: &str) -> bool {
    !glyph.is_ascii()
}

#[derive(Default)]
struct TileExtras {
    hand: Option<RaisedHand>,
    reaction: Option<(Reaction, u64)>,
    spotlight: bool,
    pinned: bool,
    fitted: bool,
    /// The name was changed for this meeting.
    renamed: bool,
    /// Whose tile it is.
    mri: String,
}

impl TileExtras {
    fn has_badges(&self) -> bool {
        self.hand.is_some() || self.has_chips()
    }

    fn has_chips(&self) -> bool {
        self.spotlight || self.pinned
    }

    fn spoken(&self, name: &str) -> String {
        spoken_name(name, self.renamed)
    }

    fn edited_mark(&self, color: Hsla) -> Option<impl IntoElement + use<>> {
        (self.renamed).then(|| edited_mark(color))
    }

    fn tile_id(&self) -> SharedString {
        format!("tile-{}", self.mri).into()
    }
}

/// The state of a person, under the name.
struct Caption {
    text: String,
    waiting: bool,
}

impl Caption {
    fn drawn(self) -> AnyElement {
        let label = div()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(self.text);
        if self.waiting {
            blinking(label)
        } else {
            label.into_any_element()
        }
    }
}

/// Spotlight or pin where the chip's label has no room: the icon, with the label as tooltip.
fn compact_focus_chip(
    extras: &TileExtras,
    label: String,
    glyph: IconName,
    background: Hsla,
    foreground: Hsla,
) -> AnyElement {
    div()
        .id(SharedString::from(format!("{label}-{}", extras.mri)))
        .role(Role::Image)
        .aria_label(label.clone())
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .flex_none()
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(background)
        .child(icon(glyph, 11., foreground))
        .into_any_element()
}

pub(super) fn reaction_chip(reaction: Reaction, serial: u64) -> AnyElement {
    let glyph = reaction_glyph(&reaction);
    let emoji = is_emoji_glyph(&glyph);
    div()
        .absolute()
        .right(px(12.))
        .bottom(px(32.))
        .h(px(36.))
        .min_w(px(36.))
        .when(!emoji, |chip| chip.px(px(12.)))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::popup())
        .text_size(px(if emoji { 20. } else { 13. }))
        .child(if emoji {
            crate::emoticons::picture(&glyph, 20.).into_any_element()
        } else {
            glyph.into_any_element()
        })
        .with_animation(
            ("call-reaction", serial as usize),
            Animation::new(REACTION_SHOWN),
            |chip, delta| {
                let fade = ((delta - REACTION_FADE_FROM) / (1. - REACTION_FADE_FROM)).clamp(0., 1.);
                chip.bottom(px(32. + REACTION_RISE * delta))
                    .opacity(1. - fade)
            },
        )
        .into_any_element()
}

fn badges_above_plate(size: TileSize, extras: &TileExtras) -> bool {
    let two_lines = hand_needs_small_badges(size, extras) && extras.has_chips();
    size.height
        >= if two_lines {
            BADGE_LINES_ABOVE_PLATE_MIN
        } else {
            BADGES_ABOVE_PLATE_MIN
        }
}

/// Whether a raised hand leaves no room for badges of full size.
fn hand_needs_small_badges(size: TileSize, extras: &TileExtras) -> bool {
    let min_width = if extras.has_chips() {
        HAND_AND_CHIPS_MIN_WIDTH
    } else {
        HAND_BADGE_MIN_WIDTH
    };
    extras.hand.is_some() && size.width < min_width
}

/// Spotlight and pin, in that order. Without room for the words they are in the tooltip.
fn focus_badges(extras: &TileExtras, compact: bool) -> Vec<AnyElement> {
    let spotlight = extras.spotlight.then(|| {
        if compact {
            let dark = hsla(0., 0., 0.08, 1.);
            let label = tr("calls.organizer.spotlight");
            compact_focus_chip(extras, label, IconName::Star, theme::amber(), dark)
        } else {
            spotlight_chip().into_any_element()
        }
    });
    let pin = extras.pinned.then(|| {
        if compact {
            let shade = hsla(0., 0., 0., 0.6);
            let label = tr("sidebar.pinned");
            compact_focus_chip(extras, label, IconName::Frame, shade, theme::white())
        } else {
            pin_chip().into_any_element()
        }
    });
    spotlight.into_iter().chain(pin).collect()
}

/// Raised hand, spotlight and pin, in that order. `compact` sizes them for a name plate.
fn badge_row(extras: &TileExtras, compact: bool) -> Option<Div> {
    extras.has_badges().then(|| {
        h_flex()
            .flex_none()
            .gap(px(if compact { 4. } else { 6. }))
            .items_center()
            .children(extras.hand.as_ref().map(|hand| hand_badge(hand, compact)))
            .children(focus_badges(extras, compact))
    })
}

/// The hand above spotlight and pin, for a tile whose avatar leaves no room for one row.
fn badge_corner(extras: &TileExtras) -> Option<Div> {
    extras.has_badges().then(|| {
        v_flex()
            .items_start()
            .gap(px(2.))
            .children(extras.hand.as_ref().map(|hand| hand_badge(hand, true)))
            .child(h_flex().gap(px(4.)).children(focus_badges(extras, true)))
    })
}

fn tile_overlays(size: TileSize, extras: &TileExtras) -> Vec<AnyElement> {
    let compact = hand_needs_small_badges(size, extras);
    let badges = if compact {
        badge_corner(extras)
    } else {
        badge_row(extras, false)
    };
    let badges = badges
        .filter(|_| badges_above_plate(size, extras))
        .map(|badges| {
            let inset = px(if compact { 4. } else { 8. });
            badges
                .debug_selector(|| TILE_BADGES.into())
                .absolute()
                .top(inset)
                .left(inset)
                .into_any_element()
        });
    let reaction = extras
        .reaction
        .clone()
        .map(|(reaction, serial)| reaction_chip(reaction, serial));
    badges.into_iter().chain(reaction).collect()
}

pub fn status_line(model: &CallModel, now: Instant) -> (String, Hsla) {
    if model.lobby {
        (tr("calls.chrome.lobby_waiting"), theme::amber())
    } else if model.is_connecting() {
        (model.connecting_text().to_owned(), theme::text_muted())
    } else if model.is_reconnecting() {
        (tr("calls.chrome.reconnecting"), theme::amber())
    } else if model.view.hide_timer {
        (String::new(), theme::text_muted())
    } else {
        (model.timer_text(now), theme::text_muted())
    }
}

fn blinking(element: impl IntoElement + 'static) -> AnyElement {
    let dimmed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .is_ok_and(|elapsed| (elapsed.as_millis() / BLINK_HALF_PERIOD.as_millis()) % 2 == 1);
    div()
        .child(element)
        .opacity(if dimmed { BLINK_DIMMED_OPACITY } else { 1. })
        .into_any_element()
}

fn speaking_ring(avatar: AnyElement, speaking: bool) -> Div {
    div()
        .p(px(RING_GAP))
        .rounded_full()
        .border(px(RING_WIDTH))
        .border_color(if speaking {
            theme::green()
        } else {
            transparent_black()
        })
        .child(avatar)
}

pub(super) const MUTE_BADGE_INSET: f32 = 8.;
pub(super) const MUTE_BADGE_SIZE: f32 = 24.;

fn mute_badge() -> Div {
    div()
        .absolute()
        .top(px(MUTE_BADGE_INSET))
        .right(px(MUTE_BADGE_INSET))
        .size(px(MUTE_BADGE_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::red())
        .child(icon(IconName::MicOff, 14., theme::white()))
}

struct NamePlate {
    inset: f32,
    padding_x: f32,
    padding_y: f32,
    radius: f32,
    text_size: f32,
    max_width_share: f32,
}

fn name_plate_metrics(size: TileSize) -> NamePlate {
    if size.height < COMPACT_PLATE_BELOW {
        NamePlate {
            inset: 4.,
            padding_x: 6.,
            padding_y: 2.,
            radius: 4.,
            text_size: 11.,
            max_width_share: 0.6,
        }
    } else {
        NamePlate {
            inset: 8.,
            padding_x: 8.,
            padding_y: 4.,
            radius: 6.,
            text_size: 12.,
            max_width_share: 1.,
        }
    }
}

fn name_plate(
    size: TileSize,
    name: &str,
    caption: Option<AnyElement>,
    muted: bool,
    extras: &TileExtras,
) -> Div {
    let plate = name_plate_metrics(size);
    let short = !badges_above_plate(size, extras);
    let badges = badge_row(extras, true).filter(|_| short);
    let width_share = if badges.is_some() || caption.is_some() {
        1.
    } else {
        plate.max_width_share
    };
    let mut max_width = (size.width - 3. * plate.inset) * width_share;
    // On a short tile the plate reaches the height of the mute badge in the top right corner.
    if muted && short {
        max_width =
            max_width.min(size.width - plate.inset - MUTE_BADGE_INSET - MUTE_BADGE_SIZE - 4.);
    }
    h_flex()
        .absolute()
        .overflow_hidden()
        .left(px(plate.inset))
        .bottom(px(plate.inset))
        .max_w(px(max_width.max(0.)))
        .debug_selector(|| NAME_PLATE.into())
        .gap(px(4.))
        .items_center()
        .px(px(plate.padding_x))
        .py(px(plate.padding_y))
        .rounded(px(plate.radius))
        .bg(hsla(0., 0., 0., NAME_PLATE_BACKGROUND))
        .text_size(px(plate.text_size))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::white())
        .children(badges)
        .child(
            // The name never shrinks below its text while the row has room for it, so the caption
            // gives up all of its width first. Past that the name is held to the row and truncates.
            h_flex()
                .min_w_0()
                .gap(px(4.))
                .items_center()
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(relative(1.))
                        .truncate()
                        .when(extras.renamed, |name| name.flex_shrink(1.).min_w_0())
                        .debug_selector(|| NAME_PLATE_NAME.into())
                        .child(name.to_owned()),
                )
                .children(extras.edited_mark(theme::white().opacity(0.7)))
                .children(caption.map(|caption| {
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .debug_selector(|| NAME_PLATE_CAPTION.into())
                        .child(caption)
                })),
        )
}

/// Whether the avatar, its ring, the name and the caption fit stacked in the tile.
fn name_fits_below_avatar(size: TileSize, caption: bool) -> bool {
    let ring = 2. * (RING_GAP + RING_WIDTH);
    let caption = if caption { CAPTION_LINE } else { 0. };
    size.height >= size.avatar + ring + AVATAR_NAME_GAP + NAME_LINE + caption
}

/// Wider than any tile.
const PICTURE_SHAPE: f32 = 100.;

/// An image element takes the shape of its picture, also against a given size: a tall picture then
/// runs out of the bottom of a wide tile, and only its top shows. Only a shape narrower than the
/// tile makes it grow, so a wide one keeps it at the tile's size.
pub(super) fn picture_filling(image: Arc<RenderImage>) -> Img {
    img(ImageSource::Render(image))
        .size_full()
        .aspect_ratio(PICTURE_SHAPE)
}

fn video_tile(
    size: TileSize,
    image: Arc<RenderImage>,
    name: &str,
    speaking: bool,
    muted: bool,
    extras: &TileExtras,
) -> Stateful<Div> {
    div()
        .id(extras.tile_id())
        .group_named(tile_words(&extras.spoken(name), None, muted))
        .relative()
        .w(px(size.width))
        .h(px(size.height))
        .flex_none()
        .overflow_hidden()
        .rounded(px(TILE_RADIUS))
        .when(extras.fitted, |tile| tile.bg(theme::row_hover()))
        .border(px(VIDEO_BORDER))
        .border_color(if speaking {
            theme::green()
        } else {
            transparent_black()
        })
        .child(
            picture_filling(image)
                .debug_selector(|| "call-tile-picture".into())
                .object_fit(if extras.fitted {
                    ObjectFit::Contain
                } else {
                    ObjectFit::Cover
                })
                .rounded(px(TILE_RADIUS)),
        )
        .when(extras.hand.is_some(), |tile| {
            tile.child(hand_outline(TILE_RADIUS - VIDEO_BORDER))
        })
        .child(name_plate(size, name, None, muted, extras))
        .when(muted, |tile| tile.child(mute_badge()))
        .children(tile_overlays(size, extras))
}

fn tile(
    size: TileSize,
    avatar: AnyElement,
    name: &str,
    speaking: bool,
    muted: bool,
    caption: Option<Caption>,
    extras: &TileExtras,
) -> Stateful<Div> {
    let badge = mute_badge();
    let words = caption.as_ref().map(|caption| &*caption.text);
    let spoken = tile_words(&extras.spoken(name), words, muted);
    let caption = caption.map(Caption::drawn);
    let (below, plate) = if name_fits_below_avatar(size, caption.is_some()) {
        let below = v_flex()
            .items_center()
            .gap(px(2.))
            .max_w(px(size.width - 16.))
            .child(
                h_flex()
                    .max_w_full()
                    .gap(px(4.))
                    .items_center()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().min_w_0().truncate().child(name.to_owned()))
                    .children(extras.edited_mark(theme::text_muted())),
            )
            .children(caption);
        (Some(below), None)
    } else {
        (None, Some(name_plate(size, name, caption, muted, extras)))
    };
    v_flex()
        .id(extras.tile_id())
        .group_named(spoken)
        .relative()
        .w(px(size.width))
        .h(px(size.height))
        .items_center()
        .justify_center()
        .gap(px(AVATAR_NAME_GAP))
        .rounded(px(TILE_RADIUS))
        .bg(theme::row_hover())
        .when(extras.hand.is_some(), |tile| {
            tile.child(hand_outline(TILE_RADIUS))
        })
        .child(speaking_ring(avatar, speaking))
        .children(below)
        .children(plate)
        .when(muted, |tile| tile.child(badge))
        .children(tile_overlays(size, extras))
}

fn control_shell(id: &'static str, background: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(CONTROL_SIZE))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(background)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
}

pub(super) fn round_control(
    id: &'static str,
    glyph: IconName,
    background: Hsla,
    foreground: Hsla,
) -> Stateful<Div> {
    control_shell(id, background).child(icon(glyph, CONTROL_ICON, foreground))
}

pub fn mute_button(
    app: &Entity<AppState>,
    model: &CallModel,
    id: &'static str,
    size: f32,
) -> Stateful<Div> {
    let (glyph, background, foreground) = if model.muted {
        (IconName::MicOff, theme::red(), theme::white())
    } else {
        (IconName::Mic, theme::surface_raised(), theme::text())
    };
    mic_action(
        round_control(id, glyph, background, foreground).size(px(size)),
        app,
        model,
    )
}

fn toolbar_mic(app: &Entity<AppState>, model: &CallModel) -> Stateful<Div> {
    let glyph = if model.muted {
        IconName::MicOff
    } else {
        IconName::Mic
    };
    mic_action(
        tool_face("call-mute", glyph, tr("calls.chrome.mic"), false),
        app,
        model,
    )
}

fn mic_action(button: Stateful<Div>, app: &Entity<AppState>, model: &CallModel) -> Stateful<Div> {
    if !model.can_unmute() {
        let hint = if model.audio_off {
            tr("calls.chrome.audio_off_meeting")
        } else if model.turned_off_for_me(calling::Modality::Mic) {
            tr("calls.notice.mic_turned_off")
        } else {
            tr("calls.chrome.no_microphone")
        };
        return unusable_tool(button, tr("calls.chrome.mic"), hint);
    }
    let hint = model.unheard().map(|status| match status {
        MicStatus::Failed => tr("calls.notice.mic_start_failed"),
        MicStatus::FailedWhileSharing => tr("calls.notice.mic_unavailable_sharing"),
        _ => tr("calls.notice.mic_starting"),
    });
    let button = button.when_some(hint, |button, hint| {
        button
            .opacity(DISABLED_OPACITY)
            .aria_description(hint.clone())
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
    });
    let button = button.aria_toggled(Toggled::from(!model.muted));
    let app = app.clone();
    on_tool_click(button, tr("calls.chrome.mic").into(), move |_, _, cx| {
        cx.stop_propagation();
        app.update(cx, |state, cx| state.toggle_call_mute(cx));
    })
}

pub fn leave_button(
    app: &Entity<AppState>,
    model: &CallModel,
    id: &'static str,
    compact: bool,
) -> Stateful<Div> {
    let label = if model.is_connecting() {
        tr("common.cancel")
    } else {
        tr("common.leave")
    };
    let app = app.clone();
    h_flex()
        .id(id)
        .h(px(if compact { 28. } else { LEAVE_HEIGHT }))
        .px(px(if compact { 10. } else { 14. }))
        .gap(px(8.))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::red())
        .text_color(theme::white())
        .text_size(px(if compact { 12. } else { 13. }))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
        .child(icon(
            IconName::PhoneOff,
            if compact { 14. } else { 16. },
            theme::white(),
        ))
        .button_named(label.clone())
        .child(label)
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            app.update(cx, |state, cx| state.leave_call(cx));
        })
}

fn share_stage_element(
    app: &Entity<AppState>,
    state: &AppState,
    call: &ActiveCall,
    board: Option<AnyElement>,
) -> Option<AnyElement> {
    if call.share_stage.popped && call.model.screen_sharer.is_some() {
        return Some(popped_placeholder(app));
    }
    if call.model.screen_sharer.is_some() {
        return render_stage(app, state, StageMode::Docked, Corners::default());
    }
    board.or_else(|| whiteboard_stage(app, &call.model))
}

pub(super) fn camera_button(app: &Entity<AppState>, model: &CallModel) -> Stateful<Div> {
    let (glyph, background, foreground) = if model.camera_on {
        (IconName::Video, theme::accent(), theme::on_accent())
    } else {
        (IconName::VideoOff, theme::surface_raised(), theme::text())
    };
    camera_action(
        round_control("call-camera", glyph, background, foreground),
        app,
        model,
    )
}

fn toolbar_camera(app: &Entity<AppState>, model: &CallModel) -> Stateful<Div> {
    let glyph = if model.camera_on {
        IconName::Video
    } else {
        IconName::VideoOff
    };
    camera_action(
        tool_face("call-camera", glyph, tr("calls.chrome.camera"), false),
        app,
        model,
    )
}

fn camera_action(
    button: Stateful<Div>,
    app: &Entity<AppState>,
    model: &CallModel,
) -> Stateful<Div> {
    if !model.can_use_camera() {
        let hint = if model.turned_off_for_me(calling::Modality::Camera) {
            tr("calls.notice.camera_turned_off")
        } else {
            tr("calls.chrome.no_camera")
        };
        return unusable_tool(button, tr("calls.chrome.camera"), hint);
    }
    let button = button.aria_toggled(Toggled::from(model.camera_on));
    let app = app.clone();
    on_tool_click(button, tr("calls.chrome.camera").into(), move |_, _, cx| {
        cx.stop_propagation();
        app.update(cx, |state, cx| state.toggle_call_camera(cx));
    })
}

pub(super) fn camera_on(state: &AppState) -> bool {
    state.call.as_ref().is_some_and(|call| call.model.camera_on)
}

/// The "Show me over my content" row. It needs the camera, so it carries a
/// hint and stays inactive while the camera is off.
///
/// The menu is built once, so the row reads the camera live: while it is
/// off, the menu dims the row and gives it no hover highlight, and a click
/// or Enter does nothing and leaves the menu open. Once the camera comes
/// on, the row toggles again without reopening the menu.
fn standout_switch_item(app: &Entity<AppState>) -> PopupMenuItem {
    let render_app = app.clone();
    let inactive_app = app.clone();
    let toggled_app = app.clone();
    let app = app.clone();
    PopupMenuItem::element(move |_, cx| {
        let state = render_app.read(cx);
        let camera_on = camera_on(state);
        v_flex()
            .id("call-share-standout-row")
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .gap(px(16.))
                    .items_center()
                    .justify_between()
                    .child(tr("calls.chrome.show_me_over_content"))
                    .child(menu_switch("call-share-standout", standout_on(state))),
            )
            .when(!camera_on, |row| {
                row.child(
                    div()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(tr("calls.chrome.camera_on_first")),
                )
            })
    })
    .aria_label(tr("calls.chrome.show_me_over_content"))
    .toggled_when(move |cx| standout_on(toggled_app.read(cx)))
    .inactive_when(move |cx| !camera_on(inactive_app.read(cx)))
    .keep_open(true)
    .on_click(move |_, _, cx| {
        app.update(cx, |state, cx| {
            // The menu already ignores a click while the row is inactive;
            // this keeps the camera rule even if that check is bypassed.
            if camera_on(state) {
                state.set_call_share_standout(!state.call_share_standout, cx)
            }
        })
    })
}

/// Whether the standout switch shows on: it needs the camera.
pub(super) fn standout_on(state: &AppState) -> bool {
    state.call_share_standout && camera_on(state)
}

/// The switch rows at the top of the share menu. They toggle in place and
/// keep the menu open; only picking what to share closes it.
fn share_switch_items(app: &Entity<AppState>) -> [PopupMenuItem; 3] {
    [
        switch_item(
            "call-share-sound",
            tr("calls.chrome.include_computer_sound"),
            app,
            |state| state.call_share_sound,
            |state, cx| state.set_call_share_sound(!state.call_share_sound, cx),
        ),
        switch_item(
            "call-share-motion",
            tr("calls.chrome.optimize_motion"),
            app,
            |state| state.call_share_motion,
            |state, cx| state.set_call_share_motion(!state.call_share_motion, cx),
        ),
        standout_switch_item(app),
    ]
}

/// The Music mode row of the microphone menu. It toggles in place and
/// keeps the menu open, like the share menu's switches.
fn music_mode_item(app: &Entity<AppState>) -> PopupMenuItem {
    switch_item(
        "call-music-mode",
        tr("calls.chrome.music_mode"),
        app,
        |state| state.call_mic.music_mode,
        |state, cx| {
            let settings = MicSettings {
                music_mode: !state.call_mic.music_mode,
                ..state.call_mic
            };
            state.set_call_mic(settings, cx)
        },
    )
}

/// Teams Settings > Devices: gain and noise suppression are separate switches. Teams lists
/// noise suppression options under the switch; Rusty has only "Background noise only", so the
/// switch alone stands for it.
///
/// Music mode turns both off. The menu is built once and Music mode toggles
/// in place, so the rows read it live: while it is on, they show off, the
/// menu dims them, and a click or Enter does nothing and leaves the menu
/// open.
fn mic_processing_items(app: &Entity<AppState>) -> [PopupMenuItem; 2] {
    let gain_app = app.clone();
    let noise_app = app.clone();
    [
        switch_item(
            "call-auto-gain",
            tr("settings.devices.auto_gain"),
            app,
            |state| state.call_mic.auto_gain && !state.call_mic.music_mode,
            |state, cx| {
                let settings = MicSettings {
                    auto_gain: !state.call_mic.auto_gain,
                    ..state.call_mic
                };
                state.set_call_mic(settings, cx)
            },
        )
        .inactive_when(move |cx| gain_app.read(cx).call_mic.music_mode),
        switch_item(
            "call-noise-suppression",
            tr("settings.devices.noise_suppression"),
            app,
            |state| state.call_mic.noise_suppression && !state.call_mic.music_mode,
            |state, cx| {
                let settings = MicSettings {
                    noise_suppression: !state.call_mic.noise_suppression,
                    ..state.call_mic
                };
                state.set_call_mic(settings, cx)
            },
        )
        .inactive_when(move |cx| noise_app.read(cx).call_mic.music_mode),
    ]
}

/// Names the key to release, which differs on a Mac.
fn push_to_talk_hint() -> String {
    let keys = keys_for_label(PUSH_TO_TALK_LABEL).unwrap_or_default();
    tr_with("calls.chrome.push_to_talk", &[("keys", &keys)])
}

fn push_to_talk_chip(call: &ActiveCall) -> Option<AnyElement> {
    call.push_to_talk.is_held().then(|| {
        div()
            .id("call-push-to-talk")
            .absolute()
            .top(px(PUSH_TO_TALK_TOP))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("hint")
                    .text_reading(push_to_talk_hint())
                    .debug_selector(|| "call/push-to-talk".into())
                    .px(px(12.))
                    .py(px(6.))
                    .rounded_full()
                    .bg(hsla(0., 0., 0., NAME_PLATE_BACKGROUND))
                    .text_color(theme::white())
                    .text_size(theme::text_label())
                    .child(push_to_talk_hint()),
            )
            .into_any_element()
    })
}

/// A menu of the call header (Share, microphone, camera) fills the call window below the
/// header, so a long list of windows or devices shows as many rows as fit and scrolls only for
/// the rest.
pub(super) fn header_menu_max_height(window_height: f32, fullscreen: bool) -> f32 {
    let chrome = if fullscreen {
        0.
    } else {
        HEADER_MENU_WINDOW_CHROME
    };
    (window_height - chrome - HEADER_MENU_RESERVED_HEIGHT).max(HEADER_MENU_FLOOR_HEIGHT)
}

/// The menu before the system's own picker, which shows the screens and windows itself.
fn portal_share_items(app: &Entity<AppState>) -> Vec<PopupMenuItem> {
    let start = |label: &str, kind: ShareKind| {
        let app = app.clone();
        PopupMenuItem::new(tr(label))
            .on_click(move |_, window, cx| start_share(&app, ShareStart::Portal(kind), window, cx))
    };
    let camera_app = app.clone();
    let from_camera = PopupMenuItem::new(tr("calls.share.camera"))
        .on_click(move |_, _, cx| share_camera::open_page(&camera_app, cx));
    share_switch_items(app)
        .into_iter()
        .chain([
            PopupMenuItem::separator(),
            start("calls.chrome.share_entire_screen", ShareKind::Screen),
            start("calls.chrome.share_window", ShareKind::Window),
            from_camera,
        ])
        .collect()
}

fn share_button(
    app: &Entity<AppState>,
    model: &CallModel,
    menu_open: bool,
    fullscreen: bool,
) -> AnyElement {
    if model.is_presenting() {
        let app = app.clone();
        return tool_face(
            "call-share-stop",
            IconName::ScreenShareOff,
            tr("common.stop"),
            true,
        )
        .button_named(tr("calls.chrome.stop_sharing"))
        .tooltip(|window, cx| Tooltip::new(tr("calls.chrome.stop_sharing")).build(window, cx))
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            app.update(cx, |state, cx| state.stop_call_share(cx));
        })
        .into_any_element();
    }
    let face = tool_face(
        "call-share-face",
        IconName::ScreenShare,
        tr("calls.chrome.share"),
        false,
    );
    if !model.can_share() {
        let tooltip_key = if model.is_live() {
            "calls.chrome.no_share_sources"
        } else {
            "calls.chrome.sharing_when_connected"
        };
        return unusable_tool(face, tr("calls.chrome.share"), tr(tooltip_key)).into_any_element();
    }
    if !model.uses_portal_picker() {
        let app = app.clone();
        return on_tool_click(
            face.when(menu_open, |face| face.bg(theme::row_hover())),
            tr("calls.chrome.share").into(),
            move |_, _, cx| {
                cx.stop_propagation();
                app.update(cx, |state, cx| state.set_call_share_menu(true, cx));
            },
        )
        .into_any_element();
    }
    let app = app.clone();
    let open_app = app.clone();
    tool_trigger("call-share", tr("calls.chrome.share"), face)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, _| {
            let window_height = f32::from(window.viewport_size().height);
            let popup = popup
                .min_w(px(SHARE_MENU_WIDTH))
                .max_h(px(header_menu_max_height(window_height, fullscreen)))
                .scrollable(true);
            portal_share_items(&app)
                .into_iter()
                .fold(popup, PopupMenu::item)
        })
        .open(menu_open)
        .on_open_change(move |open, _, cx| {
            open_app.update(cx, |state, cx| state.set_call_share_menu(*open, cx))
        })
        .into_any_element()
}

pub(super) fn pause_label(paused: bool) -> String {
    if paused {
        tr("calls.chrome.resume_sharing")
    } else {
        tr("calls.chrome.pause_sharing")
    }
}

fn sharing_banner(app: &Entity<AppState>, model: &CallModel, sound: bool) -> Option<AnyElement> {
    let label = model.local_share_source.as_ref()?.label();
    let paused = model.share_paused;
    let sharing = if paused {
        tr("calls.chrome.sharing_paused")
    } else {
        tr_args(
            "calls.chrome.sharing_label",
            &HashMap::from([("label".to_owned(), label.to_string())]),
        )
    };
    let sound_label = if sound {
        tr("calls.chrome.computer_sound_on")
    } else {
        tr("calls.chrome.computer_sound_off")
    };
    let sound_app = app.clone();
    let pause_app = app.clone();
    let app = app.clone();
    Some(
        call_banner("call-sharing-banner", theme::accent(), theme::on_accent())
            .debug_selector(|| SHARING_BANNER_TAG.into())
            .child(
                h_flex()
                    .min_w_0()
                    .max_w(px(SHARING_TITLE_MAX_WIDTH))
                    .gap(px(12.))
                    .child(icon(IconName::ScreenShare, 16., theme::on_accent()))
                    .child(
                        div()
                            .id("sharing-label")
                            .min_w_0()
                            .truncate()
                            .text_reading(sharing.clone())
                            .child(sharing),
                    ),
            )
            .child(
                banner_buttons()
                    .child(
                        div()
                            .id("call-sharing-sound")
                            .max_w_full()
                            .min_h(px(26.))
                            .py(px(2.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .rounded_full()
                            .bg(theme::on_accent().opacity(0.2))
                            .cursor_pointer()
                            .hover(|button| button.opacity(0.9))
                            .button_named(tr("calls.chrome.include_computer_sound"))
                            .aria_toggled(Toggled::from(sound))
                            .child(div().min_w_0().text_center().child(sound_label))
                            .on_press(move |_, _, cx| {
                                sound_app
                                    .update(cx, |state, cx| state.set_call_share_sound(!sound, cx))
                            }),
                    )
                    .child(
                        div()
                            .id("call-sharing-pause")
                            .max_w_full()
                            .min_h(px(26.))
                            .py(px(2.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .rounded_full()
                            .bg(theme::on_accent().opacity(0.2))
                            .cursor_pointer()
                            .hover(|button| button.opacity(0.9))
                            .button_named(pause_label(paused))
                            .child(div().min_w_0().text_center().child(pause_label(paused)))
                            .on_press(move |_, _, cx| {
                                pause_app
                                    .update(cx, |state, cx| state.pause_call_share(!paused, cx))
                            }),
                    )
                    .child(
                        div()
                            .id("call-sharing-stop")
                            .debug_selector(|| SHARING_STOP_TAG.into())
                            .max_w_full()
                            .h(px(26.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .rounded_full()
                            .bg(theme::on_accent())
                            .text_color(theme::accent())
                            .cursor_pointer()
                            .hover(|button| button.opacity(0.9))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(tr("calls.chrome.stop_sharing")),
                            )
                            .button_named(tr("calls.chrome.stop_sharing"))
                            .on_press(move |_, _, cx| {
                                app.update(cx, |state, cx| state.stop_call_share(cx))
                            }),
                    ),
            )
            .into_any_element(),
    )
}

/// The name of the chat's button, with the number on its badge.
pub(super) fn chat_words(unread: u32) -> String {
    let unread = (unread > 0).then(|| counted(&tr("sidebar.row_unread"), unread));
    joined([tr("common.chat"), unread.unwrap_or_default()])
}

fn chat_button(app: &Entity<AppState>, open: bool, unread: u32) -> Stateful<Div> {
    let app = app.clone();
    let button = tool_face(
        "call-chat",
        IconName::MessageCircle,
        tr("common.chat"),
        open,
    )
    .relative()
    .tooltip(move |window, cx| {
        Tooltip::new(if open {
            tr("calls.chrome.close_chat")
        } else {
            tr("calls.chrome.open_chat")
        })
        .build(window, cx)
    })
    .when(unread > 0, |button| {
        button.child(corner_badge(Corner::TopRight, 4.).child(count_badge(unread, false)))
    });
    let name = chat_words(if open { 0 } else { unread });
    let button = button.aria_toggled(Toggled::from(open));
    on_tool_click(button, name.into(), move |_, _, cx| {
        app.update(cx, |state, cx| state.toggle_call_chat(cx))
    })
}

fn reactions_button(app: &Entity<AppState>, model: &CallModel) -> AnyElement {
    let raised = model.own_hand.is_some();
    let face = tool_face(
        "call-reactions-face",
        IconName::FaceSlightlySmiling,
        tr("calls.chrome.reactions"),
        raised,
    );
    if !model.can_react() {
        return dimmed_tool(face, tr("calls.chrome.reactions")).into_any_element();
    }
    let app = app.clone();
    Popover::new("call-reactions-popover")
        .anchor(Anchor::TopRight)
        .offset(px(6.))
        .trigger(tool_trigger(
            "call-reactions",
            tr("calls.chrome.reactions"),
            face,
        ))
        .content(move |_, _, cx| {
            let popover = cx.entity().downgrade();
            let hand_app = app.clone();
            let hand_popover = popover.clone();
            let reactions = h_flex().id("call-reactions-row").gap(px(4.)).children(
                Reaction::ALL.into_iter().map(|reaction| {
                    let app = app.clone();
                    let popover = popover.clone();
                    div()
                        .id(ElementId::Name(reaction.name().to_owned().into()))
                        .size(px(REACTION_CELL))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .text_size(px(24.))
                        .cursor_pointer()
                        .hover(|cell| cell.bg(theme::border_strong()))
                        .button_named(reaction_text(reaction.name()))
                        .child(crate::emoticons::picture(&reaction_glyph(&reaction), 24.))
                        .on_press(move |_, window, cx| {
                            app.update(cx, |state, cx| {
                                state.send_call_reaction(reaction.clone(), cx)
                            });
                            popover
                                .update(cx, |state, cx| state.dismiss(window, cx))
                                .ok();
                        })
                }),
            );
            let hand_label = if raised {
                tr("calls.chrome.lower_hand")
            } else {
                tr("calls.chrome.raise_hand")
            };
            v_flex().gap(px(6.)).child(reactions).child(
                h_flex()
                    .id("call-hand")
                    .button_named(hand_label.clone())
                    .h(px(36.))
                    .px(px(10.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(icon(
                        IconName::Hand,
                        18.,
                        if raised {
                            theme::accent_text()
                        } else {
                            theme::text()
                        },
                    ))
                    .child(div().text_size(theme::text_label()).child(hand_label))
                    .on_press(move |_, window, cx| {
                        hand_app.update(cx, |state, cx| state.toggle_call_hand(cx));
                        hand_popover
                            .update(cx, |state, cx| state.dismiss(window, cx))
                            .ok();
                    }),
            )
        })
        .into_any_element()
}

fn pop_out_tool(app: &Entity<AppState>) -> Stateful<Div> {
    let app = app.clone();
    tool_face(
        "call-pop-out",
        IconName::ExternalLink,
        tr("calls.stage.pop_out"),
        false,
    )
    .button_named(tr("calls.stage.pop_out"))
    .on_press(move |_, _, cx| app.update(cx, |state, cx| state.pop_out_stage(cx)))
}

fn shows_pop_out(call: &ActiveCall) -> bool {
    call.model.screen_sharer.is_some() && !call.share_stage.popped
}

fn leave_group(app: &Entity<AppState>, model: &CallModel) -> AnyElement {
    let leave = leave_button(app, model, "call-leave", false)
        .rounded(px(LEAVE_RADIUS))
        .debug_selector(|| "shell/islands/main/call-header/leave".into());
    if !has_leave_menu(model) {
        return leave.into_any_element();
    }
    h_flex()
        .flex_none()
        .gap(px(1.))
        .child(leave.rounded_r(px(0.)))
        .child(leave_menu(app))
        .into_any_element()
}

fn has_leave_menu(model: &CallModel) -> bool {
    model.kind == CallKind::Meeting && model.can_end_meeting
}

fn leave_menu(app: &Entity<AppState>) -> impl IntoElement {
    let app = app.clone();
    Button::new("call-leave-menu")
        .accessibility_label(more_for(&tr("common.leave")))
        .ghost()
        .p_0()
        .w(px(SPLIT_CHEVRON_WIDTH))
        .h(px(LEAVE_HEIGHT))
        .rounded_r(px(LEAVE_RADIUS))
        .child(
            div()
                .id("call-leave-menu-face")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded_r(px(LEAVE_RADIUS))
                .bg(theme::red())
                .cursor_pointer()
                .hover(|face| face.opacity(0.85))
                .child(icon(IconName::ChevronDown, 12., theme::white())),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
            let app = app.clone();
            popup.min_w(px(MENU_WIDTH)).item(
                PopupMenuItem::new(tr("calls.chrome.end_meeting_for_all"))
                    .icon(IconName::PhoneOff)
                    .on_click(move |_, window, cx| {
                        confirm_meeting_action(&app, MeetingAction::End, window, cx)
                    }),
            )
        })
}

pub(super) fn device_items(
    entries: Vec<DeviceEntry>,
    selected: &calling::DeviceChoice,
    pick: impl Fn(calling::DeviceChoice, &mut App) + Clone + 'static,
) -> Vec<PopupMenuItem> {
    entries
        .into_iter()
        .map(|entry| {
            let pick = pick.clone();
            let choice = entry.choice.clone();
            PopupMenuItem::new(device_name(&entry))
                .checked(&entry.choice == selected)
                .on_click(move |_, _, cx| pick(choice.clone(), cx))
        })
        .collect()
}

fn devices_menu(
    popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
    meter: Entity<MicLevelMeter>,
    volume: Entity<SpeakerVolume>,
    max_height: f32,
) -> PopupMenu {
    if model.audio_off {
        return popup.item(PopupMenuItem::new(tr("calls.chrome.audio_off_meeting")).disabled(true));
    }
    let input_app = app.clone();
    let output_app = app.clone();
    let inputs = device_items(
        model.devices.input_entries(),
        &model.input_in_use(),
        move |choice, cx| {
            input_app.update(cx, |state, cx| state.select_call_input(choice, cx));
        },
    );
    let outputs = device_items(
        model.devices.output_entries(),
        &model.output_in_use(),
        move |choice, cx| {
            output_app.update(cx, |state, cx| state.select_call_output(choice, cx));
        },
    );
    let mut popup = popup
        .min_w(px(MENU_WIDTH))
        .max_h(px(max_height))
        .scrollable(true)
        .item(PopupMenuItem::label(tr("calls.chrome.speaker")));
    for item in outputs {
        popup = popup.item(item);
    }
    popup = popup
        .item(speaker_volume_item(app, volume))
        .separator()
        .item(PopupMenuItem::label(tr("calls.chrome.microphone")));
    if model.listen_only {
        popup = popup.item(PopupMenuItem::new(tr("calls.chrome.no_microphone")).disabled(true));
    } else {
        for item in inputs {
            popup = popup.item(item);
        }
        popup = popup.item(mic_level_item(meter));
    }
    popup = popup.separator();
    for item in mic_processing_items(app) {
        popup = popup.item(item);
    }
    popup.item(music_mode_item(app))
}

fn mic_menu_button(app: &Entity<AppState>, fullscreen: bool) -> impl IntoElement {
    let app = app.clone();
    split_chevron(
        "call-mic-menu",
        "call-mic-menu-face",
        &tr("calls.chrome.mic"),
    )
    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, cx| {
        if app.read(cx).call.is_none() {
            return popup;
        }
        let meter = cx.new(|cx| MicLevelMeter::new(app.clone(), cx));
        let volume = cx.new(|cx| SpeakerVolume::new(app.clone(), window, cx));
        let state = app.read(cx);
        let Some(call) = state.call.as_ref() else {
            return popup;
        };
        let max_height =
            header_menu_max_height(f32::from(window.viewport_size().height), fullscreen);
        devices_menu(popup, &app, &call.model, meter, volume, max_height)
    })
}

pub(super) fn person_tile(
    app: &Entity<AppState>,
    state: &AppState,
    model: &CallModel,
    remote: &Tile,
    size: TileSize,
    now: Instant,
) -> AnyElement {
    let element = plain_person_tile(state, model, remote, size, now);
    with_tile_menu(app, &remote.mri, &remote.name, false, remote.muted, element)
}

pub(super) fn plain_person_tile(
    state: &AppState,
    model: &CallModel,
    remote: &Tile,
    size: TileSize,
    now: Instant,
) -> AnyElement {
    let extras = TileExtras {
        hand: RaisedHand::of(model, remote),
        reaction: model
            .chip_of(&remote.mri, now)
            .map(|chip| (chip.reaction.clone(), chip.serial)),
        spotlight: remote.spotlight.is_some(),
        pinned: model.is_pinned(&remote.mri),
        fitted: model.is_fitted(&remote.mri),
        renamed: remote.renamed,
        mri: remote.mri.clone(),
    };
    person_tile_body(state, model, remote, size, now, &extras)
}

fn person_tile_body(
    state: &AppState,
    model: &CallModel,
    remote: &Tile,
    size: TileSize,
    now: Instant,
    extras: &TileExtras,
) -> AnyElement {
    let video = state
        .call
        .as_ref()
        .filter(|_| !remote.on_hold && (remote.has_video || model.is_one_to_one()))
        .and_then(|call| {
            call.pictures
                .live(&VideoKey::Person(remote.mri.clone()), now)
        });
    let name = state
        .directory
        .tagged_name(&remote.mri, &remote.name, usize::MAX);
    if let Some(image) = video {
        return video_tile(
            size,
            image,
            &name,
            model.tile_speaking(remote),
            remote.muted,
            extras,
        )
        .into_any_element();
    }
    let waiting = remote.state == TileState::Invited;
    let avatar = person_avatar(
        &state.directory,
        remote.user_id.as_deref(),
        &remote.name,
        size.avatar,
    );
    let caption = model.tile_caption(remote).map(|text| Caption {
        text: text.to_owned(),
        waiting,
    });
    tile(
        size,
        avatar,
        &name,
        model.tile_speaking(remote),
        remote.muted,
        caption,
        extras,
    )
    .into_any_element()
}

pub(super) fn own_tile(
    app: &Entity<AppState>,
    state: &AppState,
    model: &CallModel,
    size: TileSize,
    now: Instant,
) -> AnyElement {
    let own_mri = model.own_mri.clone().unwrap_or_default();
    let element = plain_own_tile(state, model, size, now);
    if own_mri.is_empty() {
        return element;
    }
    let you = own_name(model, usize::MAX);
    with_tile_menu(app, &own_mri, &you, true, model.muted, element)
}

pub(super) fn plain_own_tile(
    state: &AppState,
    model: &CallModel,
    size: TileSize,
    now: Instant,
) -> AnyElement {
    let own_mri = model.own_mri.as_deref().unwrap_or_default();
    let extras = TileExtras {
        hand: RaisedHand::own(model),
        reaction: model
            .own_chip(now)
            .map(|chip| (chip.reaction.clone(), chip.serial)),
        spotlight: model.own_spotlight.is_some(),
        pinned: model.is_pinned(own_mri),
        fitted: false,
        renamed: model.own_renamed.is_some(),
        mri: own_mri.to_owned(),
    };
    own_tile_body(state, model, size, now, &extras)
}

fn own_tile_body(
    state: &AppState,
    model: &CallModel,
    size: TileSize,
    now: Instant,
    extras: &TileExtras,
) -> AnyElement {
    let me = state.directory.me.as_ref();
    let you = own_name(model, usize::MAX);
    let self_view = state
        .call
        .as_ref()
        .and_then(|call| call.pictures.live(&VideoKey::LocalCamera, now));
    if let Some(image) = self_view {
        return video_tile(size, image, &you, model.local_speaking, model.muted, extras)
            .into_any_element();
    }
    let avatar = person_avatar(
        &state.directory,
        me.map(|person| person.user_id.as_str()),
        me.map_or(you.as_str(), |person| person.display_name.as_str()),
        size.avatar,
    );
    tile(
        size,
        avatar,
        &you,
        model.local_speaking,
        model.muted,
        None,
        extras,
    )
    .into_any_element()
}

/// Room kept for "Return to main meeting" in a breakout room, from the
/// length of its label in the current language.
pub fn return_main_reserve() -> f32 {
    tr("calls.chrome.return_main").chars().count() as f32 * RETURN_MAIN_CHAR_WIDTH
        + RETURN_MAIN_PADDING
}

fn has_return_main(model: &CallModel) -> bool {
    model
        .breakout
        .as_ref()
        .is_some_and(|room| room.main.is_some())
}

/// The width the fold has to keep free beyond the fixed controls so that
/// "Return to main meeting" fits beside Leave. The controls sit in the
/// middle of the toolbar, so the side with Leave and the return button is
/// as wide as the side with the title: both get that room. The title side
/// is already part of [`TITLE_RESERVE`] and Leave of the fixed controls.
fn return_main_room(leave_menu: bool) -> f32 {
    let side = leave_width(leave_menu) + GROUP_GAP + return_main_reserve();
    let padding = HEADER_START_PADDING + HEADER_END_PADDING + 2. * HEADER_GAP;
    (2. * side + padding - TITLE_RESERVE - leave_width(leave_menu)).max(0.)
}

/// Which controls move into "...": decided from the width of the toolbar,
/// which spans the whole call whatever the side panels take. In a breakout
/// room too narrow for "Return to main meeting" even with everything
/// folded, the return button moves into "..." as well.
fn folded_controls(
    state: &AppState,
    call: &ActiveCall,
    fullscreen: bool,
    toolbar_width: f32,
) -> FoldedControls {
    let model = &call.model;
    let has_more = model.kind != CallKind::Test;
    if !has_more {
        return FoldedControls::default();
    }
    let mut present = Vec::new();
    if state.can_manage_breakout_rooms() {
        present.push(Foldable::Rooms);
    }
    if state.can_show_meeting_apps() {
        present.push(Foldable::Apps);
    }
    if model.has_reaction_controls() {
        present.push(Foldable::Reactions);
    }
    if model.kind != CallKind::Test {
        present.push(Foldable::People);
    }
    if state.call_chat_target().is_some() {
        present.push(Foldable::Chat);
    }
    let leave_menu = has_leave_menu(model);
    let fixed = fixed_controls_width(
        model.can_use_camera(),
        has_more,
        leave_menu,
        shows_pop_out(call),
    );
    let return_room = if has_return_main(model) {
        return_main_room(leave_menu)
    } else {
        0.
    };
    let return_folded =
        has_return_main(model) && toolbar_width - TITLE_RESERVE - fixed - return_room < 0.;
    let kept = if return_folded { 0. } else { return_room };
    let mut items = in_more_menu(folded_for_width(toolbar_width, fixed + kept, &present));
    let padding = HEADER_START_PADDING + HEADER_END_PADDING + 2. * HEADER_GAP;
    if shows_pop_out(call) && toolbar_width < fixed + padding {
        items.push(Foldable::PopOut);
    }
    if return_folded {
        items.push(Foldable::ReturnMain);
    }
    FoldedControls {
        items,
        fullscreen,
        people_open: call.people_open,
        rooms_open: state.breakout_panel.is_some(),
        chat_open: call.chat_open,
        chat_unread: state.call_chat_unread(),
    }
}

/// For controls that can't fold any further. Badges, which stick out of the row, are folded by
/// then, and the added room keeps focus rings whole.
fn cut_where_the_room_ends(controls: Div) -> Div {
    controls
        .flex_shrink(1.)
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .px(px(FOCUS_RING_ROOM))
        .mx(px(-FOCUS_RING_ROOM))
}

pub fn render_call_view(
    app: &Entity<AppState>,
    state: &AppState,
    chat: Option<AnyElement>,
    fullscreen: bool,
    call_width: f32,
    people_search: Option<&PeopleSearch>,
    board: Option<AnyElement>,
) -> Option<AnyElement> {
    let call = state.call.as_ref()?;
    let model = &call.model;
    let now = Instant::now();
    let (status, status_color) = status_line(model, now);
    let folded = folded_controls(state, call, fullscreen, call_width);
    let title = state.call_title().unwrap_or_default();
    let header = h_flex()
        .w_full()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .pl(px(HEADER_START_PADDING))
        .pr(px(HEADER_END_PADDING))
        .gap(px(HEADER_GAP))
        .items_center();
    let title_group = h_flex()
        .flex_1()
        .flex_basis(px(0.))
        .min_w_0()
        .overflow_hidden()
        .gap(px(12.))
        .items_center()
        .child(icon(IconName::Phone, 18., theme::accent_text()))
        .child(
            div()
                .id("call-title")
                .heading_reading(title.clone())
                .min_w_0()
                .truncate()
                .text_size(theme::text_heading())
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .id("call-status")
                .when(!status.is_empty(), |line| line.text_reading(status.clone()))
                .flex_none()
                .text_size(theme::text_label())
                .text_color(status_color)
                .child(status),
        )
        .children(health_indicator(app, model))
        .children(recording_chip(model))
        .children(lock_chip(model))
        .children(room_chip(model));
    // Never narrower than Leave: first the title gives up its room, then the controls are cut.
    let end_group = h_flex()
        .flex_1()
        .flex_basis(px(0.))
        .justify_end()
        .gap(px(GROUP_GAP))
        .items_center()
        .children(
            (!folded.folds(Foldable::ReturnMain))
                .then(|| return_button(app, model))
                .flatten(),
        )
        .child(leave_group(app, model));

    let hold = hold_panel(app, model);
    let share_stage = share_stage_element(app, state, call, board);
    let region = stage_region(app, state, call, now, hold, share_stage);

    let shows_reactions = model.has_reaction_controls() && !folded.folds(Foldable::Reactions);
    let shows_chat = state.call_chat_target().is_some() && !folded.folds(Foldable::Chat);
    let shows_rooms = state.can_manage_breakout_rooms() && !folded.folds(Foldable::Rooms);
    let shows_people = model.kind != CallKind::Test && !folded.folds(Foldable::People);
    let shows_apps = state.can_show_meeting_apps() && !folded.folds(Foldable::Apps);
    let panels_and_reactions = h_flex()
        .gap(px(TOOL_GAP))
        .items_center()
        .when(shows_reactions, |row| {
            row.child(reactions_button(app, model))
        })
        .when(shows_chat, |row| {
            row.child(chat_button(app, call.chat_open, state.call_chat_unread()))
        })
        .when(shows_people, |row| {
            row.child(people_button(app, model, call.people_open))
        })
        .when(shows_rooms, |row| {
            row.child(breakout_button(app, state.breakout_panel.is_some()))
        })
        .when(shows_apps, |row| row.child(apps_button(app)));
    let stage_and_more = h_flex()
        .gap(px(TOOL_GAP))
        .items_center()
        .when(
            shows_pop_out(call) && !folded.folds(Foldable::PopOut),
            |row| row.child(pop_out_tool(app)),
        )
        .when(!folded.folds(Foldable::View), |row| {
            row.child(view_button(app, fullscreen))
        })
        .children(more_button(app, model, &folded, fullscreen));
    let devices = h_flex()
        .gap(px(TOOL_GAP))
        .items_center()
        .child(
            h_flex()
                .debug_selector(|| "shell/islands/main/call-header/controls/mic".into())
                .items_center()
                .child(toolbar_mic(app, model))
                .child(mic_menu_button(app, fullscreen)),
        )
        .child(
            h_flex()
                .items_center()
                .child(toolbar_camera(app, model))
                .children(camera_menu_button(
                    app,
                    model,
                    CameraMenu::of(state),
                    fullscreen,
                )),
        )
        .child(share_button(app, model, call.share_menu_open, fullscreen));
    let controls = h_flex()
        .debug_selector(|| "shell/islands/main/call-header/controls".into())
        .flex_none()
        .gap(px(GROUP_GAP))
        .items_center()
        .child(devices)
        .child(group_divider())
        .map(|row| {
            if shows_reactions || shows_chat || shows_people || shows_apps {
                row.child(panels_and_reactions).child(group_divider())
            } else {
                cut_where_the_room_ends(row)
            }
        })
        .child(stage_and_more);
    let header = header.child(title_group).child(controls).child(end_group);

    // In a window the banners belong to the stage: they sit at its top,
    // below the toolbar and beside the side panels. In full screen they
    // show and hide with the toolbar, and hovering either keeps both.
    let banners = v_flex()
        .debug_selector(|| "shell/islands/main/call-banners".into())
        .w_full()
        .flex_none()
        .children(meeting_timer_line(app, call, model))
        .children(lobby_banner(
            app,
            model,
            &state.directory,
            call.lobby_list_open,
        ))
        .children(lock_banner(app, model))
        .children(health_banner(app, model))
        .children(meeting_end_banner(app, model))
        .children(language_banner(app, model))
        .children(interpretation_banner(app, model))
        .children(speaker_banner(app, state))
        .children(lower_hand_banner(app, model))
        .children(spotlight_banner(model))
        .children(role_banner(model))
        .children(rename_banner(app, model))
        .when(
            model.camera_on && state.call_backgrounds.selection_missing(),
            |banners| {
                banners.child(
                    call_banner(
                        "call-background-banner",
                        theme::surface_raised(),
                        theme::text(),
                    )
                    .child(banner_text(tr(
                        calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE,
                    ))),
                )
            },
        )
        .children(sharing_banner(app, model, state.call_share_sound))
        .children(held_meeting_banner(app, state))
        .children(consult_banner(app, state));
    let (stage_banners, chrome_banners) = if fullscreen {
        (None, Some(banners))
    } else {
        (Some(banners), None)
    };

    // The toolbar is an island of its own across the whole call, as in
    // Teams: the side panels never take width from it.
    let toolbar = header
        .debug_selector(|| "shell/islands/main/call-header".into())
        .bg(theme::surface())
        .when(!fullscreen, |toolbar| toolbar.rounded(px(10.)));
    // In full screen, moving over the stage brings the hidden toolbar back,
    // as before the toolbar moved above the side panels.
    let move_app = app.clone();
    let stage_column = v_flex()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .bg(theme::surface())
        .when(!fullscreen, |column| column.rounded(px(10.)))
        .when(fullscreen, |column| {
            column.on_mouse_move(move |_, _, cx| {
                move_app.update(cx, |state, cx| state.touch_call_chrome(cx))
            })
        })
        .children(stage_banners)
        .child(region)
        .children(captions_overlay(model, state.filters_profanity(), now))
        .children(captions_hint_chip(model))
        .children(push_to_talk_chip(call));
    let panels: Vec<AnyElement> = chat
        .map(|chat| chat_panel(app, chat))
        .into_iter()
        .chain(
            call.transcript_open
                .then(|| state.transcript_panel.clone())
                .flatten()
                .map(IntoElement::into_any_element),
        )
        .chain(
            state
                .can_manage_breakout_rooms()
                .then(|| state.breakout_panel.clone())
                .flatten()
                .map(IntoElement::into_any_element),
        )
        .chain(people_panel(app, state, call, people_search))
        .chain(meeting_info_panel(app, call))
        .chain(app_panel(app, state))
        .collect();
    // The row below the toolbar is as wide as the call.
    let row_width = call_width;
    let count = panels.len();
    let panel_width = side_panel_width(
        state.call_view.side_panel_width as f32,
        row_width,
        count,
        ISLAND_GAP,
    );
    let inline = side_panels_inline(row_width, count, ISLAND_GAP);
    let handle = (inline && side_panel_resizable(row_width, count, ISLAND_GAP))
        .then(|| side_panel_handle(count, panel_width));
    let drag_app = app.clone();
    let up_app = app.clone();
    let up_out_app = app.clone();
    // In full screen the toolbar hides when idle. The side panels sit
    // below it, so hiding it would move their messages and composer:
    // with a panel open it stays. The banners come and go with it, so it
    // also shows to say that everybody sees you big or that your role changed.
    let chrome_visible = !panels.is_empty()
        || model.spotlight_alert.shown().is_some()
        || model.role_alert.shown().is_some()
        || model.rename_alert.shown().is_some()
        || call
            .fullscreen
            .is_none_or(|fullscreen| fullscreen.chrome_visible(now));
    let row = h_flex()
        .id("call-stage-row")
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .gap(px(ISLAND_GAP))
        .child(stage_column)
        .children(side_panels(panels, panel_width, inline, row_width))
        .children(handle)
        .on_drag_move(move |event: &DragMoveEvent<SidePanelResize>, _, cx| {
            let count = event.drag(cx).panels;
            let row = event.bounds;
            let width = side_panel_width(
                dragged_side_panel_width(
                    f32::from(row.size.width),
                    f32::from(row.from_start(event.event.position.x)),
                    count,
                    ISLAND_GAP,
                ),
                f32::from(row.size.width),
                count,
                ISLAND_GAP,
            );
            drag_app.update(cx, |state, cx| state.set_call_side_panel_width(width, cx));
        })
        // The drag ends wherever the button comes up: over the row, its
        // padding or the title bar. Both listeners run in the capture
        // phase, before any child can stop the event.
        .capture_any_mouse_up(move |event, _, cx| {
            if event.button == MouseButton::Left {
                up_app.update(cx, |state, _| state.save_call_side_panel_width());
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            up_out_app.update(cx, |state, _| state.save_call_side_panel_width());
        });
    let call_view = v_flex()
        .relative()
        .when(!fullscreen, |call_view| {
            call_view.debug_selector(|| "shell/islands/main".into())
        })
        .flex_1()
        .min_w_0()
        .h_full()
        .when(!fullscreen, |call_view| call_view.gap(px(ISLAND_GAP)))
        .map(|call_view| {
            if !fullscreen {
                call_view.child(toolbar)
            } else if chrome_visible {
                let chrome = v_flex().w_full().child(toolbar).children(chrome_banners);
                call_view.child(fullscreen_chrome("call-chrome-top", app, chrome))
            } else {
                call_view
            }
        })
        .child(row)
        // Dialogs cover the whole call, the toolbar included.
        .children(state.transfer_picker.clone())
        .children(share_panel(app, call, call_width))
        .children(share_camera_page(app, call))
        .children(options_dialog(app, call))
        .children(consent_overlay(app, model))
        .children(alone_overlay(app, call));
    Some(call_view.into_any_element())
}

/// What the side panel edge handle drags: how many panels share the width.
struct SidePanelResize {
    panels: usize,
}

/// The handle in the gap left of the leftmost side panel. Dragging it
/// changes the width all open side panels share.
fn side_panel_handle(count: usize, panel_width: f32) -> AnyElement {
    let right = panel_width * count as f32 + ISLAND_GAP * (count as f32 - 1.);
    div()
        .id("call-side-panel-handle")
        .debug_selector(|| SIDE_PANEL_HANDLE_TAG.into())
        .group("call-side-panel-handle")
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(right))
        .w(px(ISLAND_GAP))
        .flex()
        .justify_center()
        .cursor(CursorStyle::ResizeLeftRight)
        .child(
            div()
                .w(px(2.))
                .h_full()
                .rounded_full()
                .group_hover("call-side-panel-handle", |line| line.bg(theme::accent())),
        )
        .on_drag(SidePanelResize { panels: count }, |_, _, _, cx| {
            cx.new(|_| EmptyView)
        })
        .into_any_element()
}

fn side_panels(
    panels: Vec<AnyElement>,
    panel_width: f32,
    inline: bool,
    row_width: f32,
) -> Vec<AnyElement> {
    let panels: Vec<AnyElement> = panels
        .into_iter()
        .map(|panel| {
            div()
                .w(px(panel_width))
                .h_full()
                .flex_shrink(1.)
                .min_w_0()
                .child(panel)
                .into_any_element()
        })
        .collect();
    if panels.is_empty() || inline {
        return panels;
    }
    let count = panels.len() as f32;
    let panels_width = panel_width * count + ISLAND_GAP * (count - 1.);
    vec![
        h_flex()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .gap(px(ISLAND_GAP))
            .w(px(panels_width.min(row_width)))
            .occlude()
            .children(panels)
            .into_any_element(),
    ]
}

fn fullscreen_chrome(id: &'static str, app: &Entity<AppState>, content: Div) -> Stateful<Div> {
    let hover_app = app.clone();
    div()
        .id(id)
        .w_full()
        .flex_none()
        .on_hover(move |hovered, _, cx| {
            hover_app.update(cx, |state, cx| state.set_call_chrome_hovered(*hovered, cx))
        })
        .child(content)
}

fn chat_panel(app: &Entity<AppState>, chat: impl IntoElement) -> AnyElement {
    let app = app.clone();
    side_panel(
        "call-chat-panel",
        tr("common.chat"),
        tr("calls.chrome.close_chat"),
        move |cx| app.update(cx, |state, cx| state.toggle_call_chat(cx)),
        chat,
    )
    .debug_selector(|| CHAT_PANEL_TAG.into())
    .into_any_element()
}

pub fn side_panel(
    panel_id: &'static str,
    title: impl Into<SharedString>,
    close_tooltip: impl Into<SharedString>,
    on_close: impl Fn(&mut App) + 'static,
    body: impl IntoElement,
) -> Stateful<Div> {
    let (title, close_tooltip) = (title.into(), close_tooltip.into());
    v_flex()
        .id(panel_id)
        .size_full()
        .flex_shrink(1.)
        .min_w_0()
        .rounded(px(10.))
        .overflow_hidden()
        .bg(theme::surface())
        .child(
            h_flex()
                .w_full()
                .h(px(CHAT_HEADER_HEIGHT))
                .flex_none()
                .pl(px(20.))
                .pr(px(12.))
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .id("title")
                        .heading_reading(title.clone())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .id(ElementId::Name(format!("{panel_id}-close").into()))
                        .flex_none()
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::row_hover()))
                        .button_named(close_tooltip.clone())
                        .tooltip(move |window, cx| {
                            Tooltip::new(close_tooltip.clone()).build(window, cx)
                        })
                        .child(icon(IconName::Close, 14., theme::text_muted()))
                        .on_press(move |_, _, cx| on_close(cx)),
                ),
        )
        .child(body)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::component::menu::PopupMenuItem;
    use gpui_kit::{AppContext as _, InteractiveElement as _, TestAppContext, VisualTestContext};
    use store::Store;

    use super::{
        BADGES_ABOVE_PLATE_MIN, HEADER_MENU_RESERVED_HEIGHT, HEADER_MENU_WINDOW_CHROME, NAME_PLATE,
        TILE_BADGES, TileExtras, TileSize, VIDEO_BORDER, badges_above_plate,
        header_menu_max_height, mic_processing_items, music_mode_item, name_fits_below_avatar,
        name_plate_metrics, push_to_talk_hint, share_switch_items,
    };
    use crate::app_state::{AppState, Mode};
    use crate::call::{CallModel, Tile};
    use crate::views::call_window::{CALL_WINDOW_MIN_SIZE, CALL_WINDOW_SIZE};
    use crate::views::hand_badge::{HAND_BADGE, HAND_OUTLINE, RaisedHand};
    use crate::views::shortcuts::{PUSH_TO_TALK_LABEL, keys_for_label};
    use crate::views::title_bar::TITLE_BAR_HEIGHT;

    /// The old fixed 460 px showed about four windows. The menu now grows with the call window
    /// and, from the smallest call window up, ends above the window's bottom edge.
    #[test]
    fn reactions_from_the_picker_of_teams_are_pictures() {
        for (name, glyph) in [
            ("mindblown", "\u{1F92F}"),
            ("no", "\u{1F645}"),
            ("sad", "\u{1F622}"),
        ] {
            let reaction = calling::Reaction::from_name(name).unwrap();
            assert_eq!(super::reaction_glyph(&reaction), glyph);
        }
    }

    #[test]
    fn the_share_menu_fills_the_call_window_and_stays_inside_it() {
        let menu_top = TITLE_BAR_HEIGHT + super::HEADER_HEIGHT;
        for height in [CALL_WINDOW_MIN_SIZE.1, CALL_WINDOW_SIZE.1, 1400.] {
            let menu = header_menu_max_height(height, false);
            assert!(menu_top + menu < height, "{height}: {menu}");
            assert_eq!(
                menu,
                height - HEADER_MENU_WINDOW_CHROME - HEADER_MENU_RESERVED_HEIGHT
            );
        }
        assert!(header_menu_max_height(CALL_WINDOW_SIZE.1, false) > 460.);
    }

    /// Full screen has no title bar, so the menu takes that height for more windows too.
    #[test]
    fn the_share_menu_takes_the_title_bar_height_in_full_screen() {
        let height = 1080.;
        let menu = header_menu_max_height(height, true);
        assert!(super::HEADER_HEIGHT + menu < height, "{menu}");
        assert_eq!(menu, height - HEADER_MENU_RESERVED_HEIGHT);
        assert!(menu > header_menu_max_height(height, false));
    }

    /// The element took the picture's shape before, so a tall one ran out of the tile.
    #[gpui_kit::test]
    fn a_picture_of_any_shape_stays_inside_its_tile(cx: &mut TestAppContext) {
        use gpui_kit::{IntoElement as _, point, px, size};
        let window = cx.add_empty_window();
        for (width, height) in [(36, 64), (64, 36), (48, 48)] {
            for tile in [480., 160.] {
                let picture = image::RgbaImage::new(width, height);
                let image = Arc::new(gpui_kit::RenderImage::new(vec![image::Frame::new(picture)]));
                let tile = TileSize::sixteen_by_nine(tile);
                window.draw(point(px(0.), px(0.)), size(px(800.), px(600.)), |_, _| {
                    super::video_tile(tile, image, "", false, false, &Default::default())
                        .into_any_element()
                });
                let bounds = window.debug_bounds("call-tile-picture").unwrap();
                assert_eq!(
                    bounds.size,
                    size(px(tile.width - 4.), px(tile.height - 4.)),
                    "{width}x{height}"
                );
            }
        }
    }

    struct PanelOverStage(std::rc::Rc<std::cell::Cell<usize>>);

    impl gpui_kit::Render for PanelOverStage {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{
                IntoElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
                div, px,
            };
            let clicks = self.0.clone();
            div()
                .relative()
                .w(px(400.))
                .h(px(300.))
                .child(
                    div()
                        .id("stage")
                        .size_full()
                        .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                )
                .children(super::side_panels(
                    vec![div().size_full().into_any_element()],
                    200.,
                    false,
                    400.,
                ))
        }
    }

    #[gpui_kit::test]
    fn a_click_in_a_side_panel_does_not_reach_the_shared_screen(cx: &mut TestAppContext) {
        use gpui_kit::{point, px};
        prepare_theme(cx);
        let clicks = std::rc::Rc::new(std::cell::Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| PanelOverStage(clicks)
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(point(px(300.), px(100.)), Default::default());
        assert_eq!(clicks.get(), 0);
        cx.simulate_click(point(px(100.), px(100.)), Default::default());
        assert_eq!(clicks.get(), 1);
    }

    struct HandTile {
        model: CallModel,
        size: TileSize,
        video: bool,
        speaking: bool,
        marked: bool,
    }

    impl HandTile {
        fn new(model: CallModel, width: f32) -> Self {
            HandTile {
                model,
                size: TileSize::sixteen_by_nine(width),
                video: false,
                speaking: false,
                marked: false,
            }
        }

        fn extras(&self) -> TileExtras {
            TileExtras {
                hand: match self.model.tiles.first() {
                    Some(tile) => RaisedHand::of(&self.model, tile),
                    None => RaisedHand::own(&self.model),
                },
                spotlight: self.marked,
                pinned: self.marked,
                ..Default::default()
            }
        }
    }

    impl gpui_kit::Render for HandTile {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{IntoElement as _, Styled as _, div, px};
            let extras = self.extras();
            let tile = if self.video {
                let picture = image::RgbaImage::new(64, 36);
                let image = Arc::new(gpui_kit::RenderImage::new(vec![image::Frame::new(picture)]));
                super::video_tile(self.size, image, "Ada", self.speaking, true, &extras)
            } else {
                let avatar = div()
                    .size(px(self.size.avatar))
                    .debug_selector(|| "avatar".into())
                    .into_any_element();
                super::tile(self.size, avatar, "Ada", self.speaking, true, None, &extras)
            };
            tile.debug_selector(|| "tile".into())
        }
    }

    fn drawn(tile: HandTile, cx: &mut TestAppContext) -> &mut VisualTestContext {
        let (_, cx) = cx.add_window_view(|_, _| tile);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx
    }

    /// The first tile, or the own one, has a hand of this rank. With `own` nobody else has one.
    fn call_with_hand(rank: u64, own: bool) -> CallModel {
        let guest = |rank: u64| {
            let mut tile = Tile::invited(&format!("8:orgid:{rank}"), "Ada");
            tile.hand = Some(rank);
            tile
        };
        let mut model = CallModel::meeting("Standup", false);
        if own {
            model.own_hand = Some(rank);
        } else {
            model.tiles.extend((1..=rank).rev().map(guest));
        }
        model
    }

    fn prepare_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
    }

    /// Small gallery and strip tiles, and both sides of each width where the badges change.
    const WIDTHS: [f32; 9] = [128., 159., 160., 186., 220., 359., 360., 480., 640.];

    /// The words "Hand raised" ran over the avatar in a small gallery.
    #[gpui_kit::test]
    fn the_badges_stay_clear_of_the_avatar(cx: &mut TestAppContext) {
        prepare_theme(cx);
        for (rank, own) in [
            (1, false),
            (20, false),
            (21, false),
            (1, true),
            (u64::MAX, true),
        ] {
            for width in WIDTHS {
                for marked in [false, true] {
                    let mut tile = HandTile::new(call_with_hand(rank, own), width);
                    tile.marked = marked;
                    assert!(badges_above_plate(tile.size, &tile.extras()));
                    let cx = drawn(tile, cx);
                    let badges = cx.debug_bounds(TILE_BADGES).unwrap();
                    let avatar = cx.debug_bounds("avatar").unwrap();
                    assert!(
                        badges.right() < avatar.left() || badges.bottom() < avatar.top(),
                        "hand {rank}, own {own}, {width} px, marked {marked}: {badges:?}"
                    );
                }
            }
        }
    }

    /// A video tile always has a name plate at the bottom.
    #[gpui_kit::test]
    fn the_badges_end_above_the_name_plate(cx: &mut TestAppContext) {
        prepare_theme(cx);
        for width in WIDTHS {
            let mut tile = HandTile::new(call_with_hand(20, false), width);
            (tile.marked, tile.video) = (true, true);
            assert!(badges_above_plate(tile.size, &tile.extras()));
            let cx = drawn(tile, cx);
            let badges = cx.debug_bounds(TILE_BADGES).unwrap();
            let plate = cx.debug_bounds(NAME_PLATE).unwrap();
            assert!(
                badges.bottom() <= plate.top(),
                "{width} px: {badges:?} {plate:?}"
            );
        }
    }

    /// The words are longest in other languages, and a muted person has a badge at the far end.
    #[gpui_kit::test]
    fn the_badges_end_before_the_mute_badge_in_every_language(cx: &mut TestAppContext) {
        use gpui_kit::px;
        prepare_theme(cx);
        let _lock = crate::i18n::locale_test_lock();
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            for width in WIDTHS {
                let mut tile = HandTile::new(call_with_hand(20, false), width);
                tile.marked = true;
                let cx = drawn(tile, cx);
                let badges = cx.debug_bounds(TILE_BADGES).unwrap();
                let mute_badge = px(super::MUTE_BADGE_INSET + super::MUTE_BADGE_SIZE);
                let room = if gpui_kit::mirrored() {
                    badges.left()
                } else {
                    px(width) - badges.right()
                };
                assert!(room > mute_badge, "{locale}, {width} px: {badges:?}");
            }
        }
        app_base::ui_locale::apply_locale("en");
    }

    struct CallTile {
        state: gpui_kit::Entity<AppState>,
        model: CallModel,
    }

    impl gpui_kit::Render for CallTile {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            cx: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            let (state, model) = (self.state.read(cx), &self.model);
            let (size, now) = (TileSize::sixteen_by_nine(320.), std::time::Instant::now());
            match model.tiles.first() {
                Some(tile) => super::plain_person_tile(state, model, tile, size, now),
                None => super::plain_own_tile(state, model, size, now),
            }
        }
    }

    #[gpui_kit::test]
    fn the_tiles_of_a_call_show_a_raised_hand(cx: &mut TestAppContext) {
        prepare_theme(cx);
        for own in [true, false] {
            for raised in [true, false] {
                let store = Arc::new(Store::open_in_memory().unwrap());
                let state = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
                let mut model = call_with_hand(1, own);
                if !raised {
                    model.own_hand = None;
                    model.tiles.iter_mut().for_each(|tile| tile.hand = None);
                }
                let (_, cx) = cx.add_window_view(|_, _| CallTile { state, model });
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let shown = cx.debug_bounds(HAND_BADGE).is_some();
                assert_eq!(shown, raised, "own {own}");
            }
        }
    }

    /// The outline goes around the whole tile, inside the green border of a speaking person's
    /// video.
    #[gpui_kit::test]
    fn a_raised_hand_outlines_the_tile_inside_the_speaking_border(cx: &mut TestAppContext) {
        use gpui_kit::px;
        prepare_theme(cx);
        for own in [true, false] {
            for width in [96., 160., 640.] {
                for (video, speaking) in
                    [(false, false), (false, true), (true, false), (true, true)]
                {
                    let mut tile = HandTile::new(call_with_hand(1, own), width);
                    (tile.video, tile.speaking) = (video, speaking);
                    let cx = drawn(tile, cx);
                    let bounds = cx.debug_bounds("tile").unwrap();
                    let border = px(if video { VIDEO_BORDER } else { 0. });
                    assert_eq!(
                        cx.debug_bounds(HAND_OUTLINE),
                        Some(bounds.inset(border)),
                        "own {own}, {width} px, video {video}, speaking {speaking}"
                    );
                }
            }
        }
    }

    #[gpui_kit::test]
    fn a_tile_without_a_raised_hand_has_no_badge_and_no_outline(cx: &mut TestAppContext) {
        prepare_theme(cx);
        for video in [true, false] {
            let mut tile = HandTile::new(CallModel::meeting("Standup", false), 320.);
            (tile.video, tile.speaking) = (video, true);
            let cx = drawn(tile, cx);
            assert_eq!(cx.debug_bounds(HAND_BADGE), None);
            assert_eq!(cx.debug_bounds(HAND_OUTLINE), None);
        }
    }

    /// Below the height for a badge row, the badge sits in the name plate.
    #[gpui_kit::test]
    fn a_very_short_tile_shows_the_hand_inside(cx: &mut TestAppContext) {
        prepare_theme(cx);
        for rank in [1, 20, 21] {
            let tile = HandTile::new(call_with_hand(rank, false), 96.);
            assert!(!badges_above_plate(tile.size, &tile.extras()));
            let cx = drawn(tile, cx);
            let (badge, tile) = (
                cx.debug_bounds(HAND_BADGE).unwrap(),
                cx.debug_bounds("tile").unwrap(),
            );
            assert!(badge.is_contained_within(&tile), "{rank}: {badge:?}");
        }
    }

    /// The share menu's switches toggle in place: the menu stays open so the
    /// user can set several options before picking what to share.
    #[gpui_kit::test]
    fn share_switches_keep_the_menu_open(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let items = cx.update(|_| share_switch_items(&app));
        assert!(items.iter().all(PopupMenuItem::keeps_open));
    }

    /// Without a camera, the standout row is inactive; the other share
    /// switches never are.
    #[gpui_kit::test]
    fn share_standout_is_inactive_without_a_camera(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let [sound, motion, standout] = cx.update(|_| share_switch_items(&app));
        assert!(!cx.update(|cx| sound.is_inactive(cx)));
        assert!(!cx.update(|cx| motion.is_inactive(cx)));
        assert!(cx.update(|cx| standout.is_inactive(cx)));
    }

    /// Music mode in the microphone menu toggles in place like the share
    /// menu's switches.
    #[gpui_kit::test]
    fn music_mode_switch_keeps_the_menu_open(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let item = cx.update(|_| music_mode_item(&app));
        assert!(item.keeps_open());
    }

    /// The gain and noise suppression switches toggle in place and are
    /// inactive exactly while Music mode is on, read live from the state.
    #[gpui_kit::test]
    fn mic_processing_switches_are_inactive_while_music_mode_is_on(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let items = cx.update(|_| mic_processing_items(&app));
        assert!(items.iter().all(PopupMenuItem::keeps_open));
        for music_mode in [true, false] {
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    let settings = calling::MicSettings {
                        music_mode,
                        ..state.call_mic
                    };
                    state.set_call_mic(settings, cx)
                })
            });
            for item in &items {
                assert_eq!(cx.update(|cx| item.is_inactive(cx)), music_mode);
            }
        }
    }

    #[test]
    fn a_short_tile_moves_its_badges_into_the_name_plate() {
        let gallery = |height: f32| TileSize {
            width: height * 16. / 9.,
            height,
            avatar: 32.,
        };
        let one = TileExtras {
            pinned: true,
            ..Default::default()
        };
        assert!(!badges_above_plate(gallery(44.), &one));
        assert!(badges_above_plate(gallery(BADGES_ABOVE_PLATE_MIN), &one));
        assert!(badges_above_plate(gallery(121.5), &one));
    }

    #[test]
    fn a_short_avatar_tile_shows_the_name_in_a_plate() {
        let short = TileSize {
            width: 80.,
            height: 45.,
            avatar: 32.,
        };
        assert!(!name_fits_below_avatar(short, false));
        let tall = TileSize::sixteen_by_nine(640.);
        assert!(name_fits_below_avatar(tall, true));
        let between = TileSize::sixteen_by_nine(160.);
        assert!(name_fits_below_avatar(between, false));
        assert!(!name_fits_below_avatar(between, true));
        // A share gallery tile, whose name fitted below the avatar before.
        let share_gallery = TileSize {
            width: 186.,
            height: 104.6,
            avatar: 43.9,
        };
        assert!(name_fits_below_avatar(share_gallery, false));
    }

    #[test]
    fn small_strip_tiles_get_a_compact_name_plate() {
        let strip = name_plate_metrics(TileSize {
            width: 216.,
            height: 121.5,
            avatar: 48.,
        });
        assert_eq!(
            (strip.text_size, strip.inset, strip.padding_y),
            (11., 4., 2.)
        );
        assert!(strip.max_width_share < 1.);
        let stage = name_plate_metrics(TileSize {
            width: 640.,
            height: 360.,
            avatar: 96.,
        });
        assert_eq!((stage.text_size, stage.inset), (12., 8.));
    }

    const PLATE_TILE: TileSize = TileSize {
        width: 400.,
        height: 225.,
        avatar: 96.,
    };

    struct PlateHost {
        name: String,
        caption: bool,
    }

    impl gpui_kit::Render for PlateHost {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{IntoElement as _, ParentElement as _, Styled as _};
            let caption = self.caption.then(|| {
                gpui_kit::div()
                    .text_size(gpui_kit::px(12.))
                    .child("Ringing")
                    .into_any_element()
            });
            gpui_kit::div()
                .relative()
                .w(gpui_kit::px(PLATE_TILE.width))
                .h(gpui_kit::px(PLATE_TILE.height))
                .child(super::name_plate(
                    PLATE_TILE,
                    &self.name,
                    caption,
                    false,
                    &super::TileExtras::default(),
                ))
        }
    }

    /// Widths of the name and the caption, and the height of the caption.
    fn plate_widths(
        cx: &mut TestAppContext,
        name: &str,
        caption: bool,
    ) -> (f32, Option<(f32, f32)>, f32) {
        let name = name.to_owned();
        let (_, cx) = cx.add_window_view(|_, _| PlateHost { name, caption });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let name = cx
            .debug_bounds(super::NAME_PLATE_NAME)
            .expect("name rendered");
        let caption = cx
            .debug_bounds(super::NAME_PLATE_CAPTION)
            .map(|bounds| (f32::from(bounds.size.width), f32::from(bounds.size.height)));
        (
            f32::from(name.size.width),
            caption,
            f32::from(name.origin.x + name.size.width),
        )
    }

    /// The name keeps its whole width while it fits; the caption only gets what is left and stays on
    /// one line.
    #[gpui_kit::test]
    fn the_caption_never_takes_width_from_the_name(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let plate = super::name_plate_metrics(PLATE_TILE);
        let span = PLATE_TILE.width - 3. * plate.inset;
        // A plate with a caption may take the whole span, one with the name alone a share of it.
        let room = span - 2. * plate.padding_x;
        let room_alone = span * plate.max_width_share - 2. * plate.padding_x;
        let full = "Maximilian Alexander Featherstonehaugh-Whittington the Third";
        let (caption_width, caption_height) =
            plate_widths(cx, "Ann", true).1.expect("caption rendered");
        assert!(
            caption_width > 20.,
            "caption beside a short name: {caption_width} px"
        );
        let mut squeezed = 0;
        for end in (3..=full.len()).step_by(2) {
            let name = &full[..end];
            let (alone, _, _) = plate_widths(cx, name, false);
            let (beside, caption, right) = plate_widths(cx, name, true);
            let content_right = plate.inset + plate.padding_x + room;
            assert!(
                right <= content_right + 0.01,
                "{name:?}: the name ends at {right} px, past the plate's content at {content_right} px"
            );
            let (caption, height) = caption.expect("caption rendered");
            assert!(
                height <= caption_height + 0.01,
                "{name:?}: a {caption} px caption wraps to {height} px, one line is {caption_height} px"
            );
            if alone < room_alone - 0.5 {
                assert!(
                    beside == alone,
                    "{name:?}: name {alone} px alone, {beside} px beside a {caption} px caption"
                );
                if alone + caption_width + 4. > room + 0.01 {
                    squeezed += 1;
                }
            }
        }
        assert!(
            squeezed > 0,
            "no name length squeezed the caption: room {room}, alone {room_alone}, caption {caption_width}"
        );
    }

    /// Every language names the bound keys, so a Mac shows Option+Space.
    #[test]
    fn push_to_talk_hint_names_the_bound_keys() {
        let _lock = crate::i18n::locale_test_lock();
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            let keys = keys_for_label(PUSH_TO_TALK_LABEL).unwrap();
            let hint = push_to_talk_hint();
            assert!(
                hint.contains(&keys) && !hint.contains("%{"),
                "{locale}: {hint}"
            );
            assert!(
                !crate::i18n::tr("calls.chrome.push_to_talk").contains("Ctrl"),
                "{locale}"
            );
        }
    }
}

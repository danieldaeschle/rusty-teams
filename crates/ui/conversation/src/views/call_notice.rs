use std::rc::Rc;

use crate::i18n::{tr, tr_with};
use crate::views::image_memory::bounded;
use app_ui_kit::key_stops::key_stops_wanted;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::{
    Disableable as _, FocusableExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::message_keys::{MessageKeys, content_with_keys};
use super::message_row::{AVATAR_GAP, AVATAR_SIZE, RowAction, day_separator, new_marker, row_id};
use super::spoken::call_label;
use super::widgets::symbol;
use crate::data::Directory;
use crate::rows::{CallCard, CallIcon, CallNotice, MessageRow, RecapCard, RecordingCard};
use crate::theme;

const ROW_TOP: f32 = 8.;
const LINE_HEIGHT: f32 = 20.;
const TEXT_SIZE: f32 = 12.;
const ICON_SIZE: f32 = 20.;
const STAMP_GAP: &str = "\u{2003}";
const CARD_TOP: f32 = 14.;
const CARD_MAX_WIDTH: f32 = 646.;
const CARD_RADIUS: f32 = 8.;
const CARD_PADDING_X: f32 = 20.;
const CARD_PADDING_TOP: f32 = 14.;
const TITLE_SIZE: f32 = 16.;
const BUTTON_HEIGHT: f32 = 32.;
const BUTTON_RADIUS: f32 = 4.;
pub const RECAP_CARD_TAG: &str = "recap-card";
pub const RECAP_VIEW_TAG: &str = "recap-card/view";
pub const RECAP_VIEW_LABEL_TAG: &str = "recap-card/view/label";
pub const RECAP_SHARE_TAG: &str = "recap-card/share";
/// A narrower title moves the buttons to the next line.
const RECAP_TITLE_MIN_WIDTH: f32 = 120.;
const VIEW_RECAP_MIN_WIDTH: f32 = 108.;
const VIEW_RECAP_SIZE: f32 = 14.;
const DIVIDER_GAP: f32 = 12.;
const CONTENT_GAP_TOP: f32 = 12.;
const CONTENT_GAP_BOTTOM: f32 = 16.;
const CHIP_MIN_WIDTH: f32 = 96.;
const CHIP_ICON_GAP: f32 = 6.;
const THUMB_WIDTH: f32 = 108.;
const THUMB_HEIGHT: f32 = 60.;
const THUMB_RADIUS: f32 = 6.;
const BADGE_INSET_RIGHT: f32 = 6.;
const BADGE_INSET_BOTTOM: f32 = 8.;
const EXPIRY_SIZE: f32 = 10.;
const EXPIRY_LINE: f32 = 24.;
const EXPIRY_ICON_GAP: f32 = 4.;

pub struct RecapActions {
    pub view_recap: RowAction,
    pub open_recording: RowAction,
    pub transcript: RowAction,
    pub share: Option<RecapShare>,
    /// Only for the person whose recording it is.
    pub remove_expiration: RowAction,
}

#[derive(Clone)]
pub struct RecapShare {
    pub copy_link: Rc<dyn Fn(&mut App)>,
    pub share: Rc<dyn Fn(&mut App)>,
}

fn share_button(share: Option<RecapShare>) -> Div {
    let button = Button::new("recap-share")
        .tab_stop(key_stops_wanted())
        .focus_ring(!key_stops_wanted())
        .ghost()
        .size(px(BUTTON_HEIGHT))
        .tooltip(tr("recap.share"))
        .child(symbol("ios_share", ICON_SIZE, theme::text_soft()));
    div()
        .debug_selector(|| RECAP_SHARE_TAG.into())
        .flex_none()
        .mt(px(2.))
        .size(px(BUTTON_HEIGHT))
        .child(match share {
            Some(share) => button
                .dropdown_menu(move |popup, _, _| {
                    let (copy_link, share) = (share.copy_link.clone(), share.share.clone());
                    popup
                        .item(
                            PopupMenuItem::new(tr("recap.copy_link"))
                                .on_click(move |_, _, cx| copy_link(cx)),
                        )
                        .item(
                            PopupMenuItem::new(tr("recap.share"))
                                .on_click(move |_, _, cx| share(cx)),
                        )
                })
                .into_any_element(),
            None => button.disabled(true).into_any_element(),
        })
}

fn notice_icon(icon: CallIcon) -> (&'static str, Hsla) {
    match icon {
        CallIcon::Record => ("radio_button_checked", theme::accent_text()),
        CallIcon::RecordStop => ("stop_circle", theme::text_muted()),
        CallIcon::Saved => ("cloud_upload", theme::text_muted()),
        CallIcon::Roster => ("group", theme::text_muted()),
        CallIcon::Missed => ("call_missed", theme::red_soft()),
        CallIcon::Call => ("call", theme::text_muted()),
        CallIcon::Video => ("videocam", theme::text_muted()),
    }
}

fn notice_text(notice: &CallNotice) -> StyledText {
    let mut text = format!("{}{STAMP_GAP}{}", notice.stamp, notice.text);
    let mut highlights = Vec::new();
    if let Some(emphasis) = &notice.emphasis {
        text.push('\u{a0}');
        let start = text.len();
        text.push_str(emphasis);
        highlights.push((
            start..text.len(),
            HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                ..HighlightStyle::default()
            },
        ));
    }
    StyledText::new(text).with_highlights(highlights)
}

fn plain_button(id: &'static str, label: String, action: RowAction) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(BUTTON_HEIGHT))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(BUTTON_RADIUS))
        .cursor_pointer()
        .when_some(action, |button, action| {
            button
                .button_named(label)
                .on_press(move |_, _, cx| action(cx))
        })
}

fn recap_header(recap: &RecapCard, open: RowAction, share: Option<RecapShare>) -> Div {
    h_flex()
        .w_full()
        .flex_wrap()
        .items_start()
        .justify_end()
        .gap(px(4.))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(RECAP_TITLE_MIN_WIDTH))
                .line_height(px(LINE_HEIGHT))
                .child(
                    div()
                        .truncate()
                        .text_size(px(TITLE_SIZE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(recap.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(TEXT_SIZE))
                        .text_color(theme::text_muted())
                        .child(recap.date_line.clone()),
                ),
        )
        .child(share_button(share))
        .child(
            plain_button("recap-view", tr("calls.recap.view"), open)
                .debug_selector(|| RECAP_VIEW_TAG.into())
                .mt(px(2.))
                .min_w(px(VIEW_RECAP_MIN_WIDTH))
                .max_w_full()
                .px(px(12.))
                .bg(theme::accent())
                .hover(|button| button.opacity(0.85))
                .text_size(px(VIEW_RECAP_SIZE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::white())
                .child(
                    div()
                        .debug_selector(|| RECAP_VIEW_LABEL_TAG.into())
                        .min_w_0()
                        .truncate()
                        .child(tr("calls.recap.view")),
                ),
        )
}

fn divider() -> Div {
    div()
        .w_full()
        .py(px(DIVIDER_GAP))
        .child(div().w_full().h(px(1.)).bg(theme::border_strong()))
}

fn transcript_chip(transcript: RowAction) -> Stateful<Div> {
    let label = tr("calls.transcript.title");
    plain_button("recap-transcript", label.clone(), transcript)
        .min_w(px(CHIP_MIN_WIDTH))
        .px(px(8.))
        .gap(px(CHIP_ICON_GAP))
        .border_1()
        .border_color(theme::border_strong())
        .bg(theme::bubble_other())
        .hover(|chip| chip.bg(theme::popup_hover()))
        .text_size(px(TEXT_SIZE))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(symbol("description", ICON_SIZE, theme::accent_text()))
        .child(label)
}

fn thumbnail_image(recording: &RecordingCard, directory: &Directory) -> AnyElement {
    let image = recording
        .thumbnail
        .as_ref()
        .and_then(|thumbnail| directory.image(&thumbnail.url));
    match image {
        Some(entry) => img(bounded(entry.path.clone()))
            .size_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => h_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(theme::code_surface())
            .when(recording.duration.is_none(), |tile| {
                tile.child(symbol("videocam", ICON_SIZE, theme::text()))
            })
            .into_any_element(),
    }
}

fn recording_thumbnail(
    recording: &RecordingCard,
    directory: &Directory,
    open: RowAction,
    remove_expiration: RowAction,
) -> Div {
    v_flex()
        .w(px(THUMB_WIDTH))
        .flex_none()
        .child(
            div()
                .id("recap-recording")
                .relative()
                .w(px(THUMB_WIDTH))
                .h(px(THUMB_HEIGHT))
                .rounded(px(THUMB_RADIUS))
                .overflow_hidden()
                .cursor_pointer()
                .hover(|tile| tile.opacity(0.92))
                .child(thumbnail_image(recording, directory))
                .children(recording.duration.clone().map(|duration| {
                    div()
                        .absolute()
                        .right(px(BADGE_INSET_RIGHT))
                        .bottom(px(BADGE_INSET_BOTTOM))
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(2.))
                        .bg(black().opacity(0.5))
                        .text_size(px(TEXT_SIZE))
                        .line_height(px(16.))
                        .text_color(theme::white())
                        .child(duration)
                }))
                .when_some(open, |tile, open| {
                    tile.button_named(tr("base.recap.default_file_name"))
                        .on_press(move |_, _, cx| open(cx))
                }),
        )
        .children(recording.expires_in_days.map(|days| {
            h_flex()
                .h(px(EXPIRY_LINE))
                .justify_center()
                .items_center()
                .gap(px(EXPIRY_ICON_GAP))
                .text_size(px(EXPIRY_SIZE))
                .text_color(theme::text_muted())
                .child(symbol("schedule", EXPIRY_SIZE, theme::text_muted()))
                .child(expiry_words(days))
        }))
        .children(
            recording
                .expires_in_days
                .and(remove_expiration)
                .map(|remove| {
                    div()
                        .id("recap-keep")
                        .pb(px(EXPIRY_LINE - EXPIRY_SIZE - 6.))
                        .text_center()
                        .text_size(px(EXPIRY_SIZE))
                        .text_color(theme::accent_text())
                        .cursor_pointer()
                        .hover(|link| link.underline())
                        .button_named(tr("recap.remove_expiration"))
                        .on_press(move |_, _, cx| remove(cx))
                        .child(tr("recap.remove_expiration"))
                }),
        )
}

pub(super) fn expiry_words(days: i64) -> String {
    if days == 1 {
        tr("calls.recap.expires_one")
    } else {
        tr_with("calls.recap.expires_many", &[("count", &days.to_string())])
    }
}

fn recap_card(recap: &RecapCard, directory: &Directory, actions: RecapActions) -> Div {
    let RecapActions {
        view_recap,
        open_recording,
        transcript,
        share,
        remove_expiration,
    } = actions;
    v_flex()
        .debug_selector(|| RECAP_CARD_TAG.into())
        .mt(px(CARD_TOP))
        .w_full()
        .max_w(px(CARD_MAX_WIDTH))
        .pt(px(CARD_PADDING_TOP))
        .px(px(CARD_PADDING_X))
        .rounded(px(CARD_RADIUS))
        .bg(theme::bubble_other())
        .shadow(card_shadow())
        .child(recap_header(recap, view_recap, share))
        .child(divider())
        .child(
            h_flex()
                .w_full()
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(TEXT_SIZE))
                                .line_height(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_soft())
                                .child(tr("calls.recap.content")),
                        )
                        .child(
                            h_flex()
                                .mt(px(CONTENT_GAP_TOP))
                                .mb(px(CONTENT_GAP_BOTTOM))
                                .when(recap.recording.transcript, |chips| {
                                    chips.child(transcript_chip(transcript))
                                }),
                        ),
                )
                .child(recording_thumbnail(
                    &recap.recording,
                    directory,
                    open_recording,
                    remove_expiration,
                )),
        )
}

fn card_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: hsla(0., 0., 0., 0.24),
            offset: point(px(0.), px(0.)),
            blur_radius: px(1.),
            spread_radius: px(0.),
            inset: false,
        },
        BoxShadow {
            color: hsla(0., 0., 0., 0.28),
            offset: point(px(0.), px(2.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        },
    ]
}

pub(super) fn notice_line(call: &CallCard, directory: &Directory, actions: RecapActions) -> Div {
    let (glyph, tint) = notice_icon(call.icon);
    h_flex()
        .w_full()
        .pt(px(ROW_TOP))
        .items_start()
        .gap(px(AVATAR_GAP))
        .child(
            h_flex()
                .w(px(AVATAR_SIZE))
                .h(px(LINE_HEIGHT))
                .flex_none()
                .justify_center()
                .items_center()
                .child(symbol(glyph, ICON_SIZE, tint)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(TEXT_SIZE))
                        .line_height(px(LINE_HEIGHT))
                        .text_color(theme::text_muted())
                        .child(notice_text(&call.notice)),
                )
                .children(
                    call.recap
                        .as_ref()
                        .map(|recap| recap_card(recap, directory, actions)),
                ),
        )
}

pub(super) fn notice_row(
    row: &MessageRow,
    call: &CallCard,
    directory: &Directory,
    actions: RecapActions,
    mut keys: MessageKeys,
) -> AnyElement {
    let line = content_with_keys(keys.inside.take(), notice_line(call, directory, actions));
    v_flex()
        .w_full()
        .px(px(20.))
        .children(row.day_header.as_deref().map(day_separator))
        .when(row.new_marker, |column| column.child(new_marker()))
        .child(
            div()
                .id(row_id(&row.key))
                .role(Role::ListItem)
                .aria_label(call_label(row, call))
                .map(|line| keys.mark(line))
                .w_full()
                .child(line),
        )
        .into_any_element()
}

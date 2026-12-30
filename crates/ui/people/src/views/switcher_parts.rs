//! Rows that the search dropdown and the results page share.

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::profile_card::previews_profile;
use super::switcher::MessageResult;
use super::switcher_rows::{FileResult, Row};
use super::switcher_server::PersonResult;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::i18n::tr_with;
use crate::theme;
use app_ui_kit::file_badge::file_badge;
use app_ui_kit::render::elements::emoji_text_with;

pub const ROW_PADDING: f32 = 6.;
pub const ROW_INSET: f32 = 6.;
pub const AVATAR_SIZE: f32 = 32.;

pub fn group_header(label: String) -> AnyElement {
    div()
        .flex_none()
        .px(px(ROW_INSET + ROW_PADDING))
        .pt(px(10.))
        .pb(px(4.))
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(label)
        .into_any_element()
}

pub fn row_id(row: &Row, index: usize) -> ElementId {
    ElementId::Name(format!("{}-{index}", row.element_id()).into())
}

pub fn row_frame(row: &Row, index: usize, highlighted: bool) -> Stateful<Div> {
    h_flex()
        .id(row_id(row, index))
        .flex_none()
        .mx(px(ROW_INSET))
        .px(px(ROW_PADDING))
        .py(px(6.))
        .min_h(px(44.))
        .gap(px(10.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(highlighted, |row| row.bg(theme::popup_hover()))
        .hover(|row| row.bg(theme::popup_hover()))
}

pub fn row_title(title: String) -> Div {
    div()
        .truncate()
        .text_size(theme::text_body())
        .text_color(theme::text())
        .child(title)
}

pub fn row_text(title: String, subtitle: String) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .child(row_title(title))
        .when(!subtitle.is_empty(), |column| {
            column.child(
                div()
                    .truncate()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(subtitle),
            )
        })
}

pub fn icon_row(frame: Stateful<Div>, name: IconName, label: String) -> Stateful<Div> {
    icon_frame(frame, name).child(row_text(label, String::new()))
}

pub fn icon_frame(frame: Stateful<Div>, name: IconName) -> Stateful<Div> {
    frame.child(
        div()
            .flex_none()
            .size(px(AVATAR_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(theme::surface_raised())
            .child(icon(name, 16., theme::text_soft())),
    )
}

pub fn file_row(frame: Stateful<Div>, file: &FileResult) -> Stateful<Div> {
    let author = file.author.as_deref().filter(|author| !author.is_empty());
    let subtitle = author.map_or_else(String::new, |author| {
        tr_with("switcher.created_by", &[("author", author)])
    });
    frame
        .child(file_badge(
            teams_core::FileKind::from_name(&file.name),
            AVATAR_SIZE,
        ))
        .child(row_text(file.name.clone(), subtitle))
}

pub fn person_photo(
    person: &PersonResult,
    app: &Entity<AppState>,
    directory: &Directory,
    size: f32,
) -> AnyElement {
    previews_profile(
        div()
            .id(format!("switch-person-avatar-{}", person.user_id))
            .flex_none(),
        app,
        &person.user_id,
    )
    .child(person_avatar(
        directory,
        Some(&person.user_id),
        &person.name,
        size,
    ))
    .into_any_element()
}

pub fn message_text(message: &MessageResult) -> StyledText {
    let sender = format!("{}: ", message.author);
    let marks: Vec<_> = message
        .matches
        .iter()
        .map(|range| {
            let mark = HighlightStyle {
                color: Some(theme::text()),
                font_weight: Some(FontWeight::BOLD),
                ..Default::default()
            };
            (range.start + sender.len()..range.end + sender.len(), mark)
        })
        .collect();
    emoji_text_with(sender + &message.snippet, marks)
}

pub fn message_row(
    frame: Stateful<Div>,
    message: &MessageResult,
    directory: &Directory,
) -> Stateful<Div> {
    let is_reply = message.jump.root_message_id.is_some();
    frame
        .items_start()
        .child(div().flex_none().pt(px(2.)).child(person_avatar(
            directory,
            message.author_id.as_deref(),
            &message.author,
            AVATAR_SIZE,
        )))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_size(theme::text_label())
                        .text_color(theme::text_soft())
                        .child(message_text(message)),
                )
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .when(is_reply, |line| {
                            line.child(icon(IconName::Reply, 12., theme::text_muted()))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(message.conversation.clone()),
                        ),
                ),
        )
        .child(
            div()
                .flex_none()
                .pt(px(2.))
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(message.date.clone()),
        )
}

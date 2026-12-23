//! How the rows look that search shows before anything is typed.

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::shortcuts::{FIND_IN_CHAT_LABEL, keys_for_label};
use super::switcher::Switcher;
use super::switcher_rows::Pick;
use super::widgets::icon;
use crate::app_state::Selection;
use crate::data::Directory;
use crate::i18n::tr;
use crate::theme;
use crate::top_people::{MAX_TOP_PEOPLE, TopPerson};

pub const FIND_ROW_TAG: &str = "switcher/find";
/// As wide as the avatars of the rows below.
const ICON_COLUMN: f32 = 28.;
const PERSON_AVATAR: f32 = 36.;

pub fn find_row(frame: Stateful<Div>, selection: &Selection) -> Stateful<Div> {
    let label = tr(match selection {
        Selection::Chat(_) => "state.find.find_in_chat",
        Selection::Channel(_) => "state.find.find_in_channel",
    });
    icon_row(frame, IconName::Search, label)
        .children(keys_for_label(FIND_IN_CHAT_LABEL).map(shortcut_hint))
        .debug_selector(|| FIND_ROW_TAG.into())
}

pub fn recent_search_row(frame: Stateful<Div>, index: usize, text: &str) -> Stateful<Div> {
    icon_row(frame, IconName::Clock, text.to_owned())
        .debug_selector(move || format!("switcher/search/{index}"))
}

fn icon_row(frame: Stateful<Div>, name: IconName, label: String) -> Stateful<Div> {
    let icon_column = h_flex()
        .flex_none()
        .w(px(ICON_COLUMN))
        .justify_center()
        .child(icon(name, 16., theme::text_muted()));
    let label = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(14.))
        .text_color(theme::text())
        .child(label);
    frame.child(icon_column).child(label)
}

fn shortcut_hint(keys: String) -> Div {
    div()
        .flex_none()
        .text_size(px(11.))
        .text_color(theme::text_muted())
        .child(keys)
}

pub fn top_people_row(
    people: &[TopPerson],
    highlighted: Option<usize>,
    directory: &Directory,
    cx: &Context<Switcher>,
) -> AnyElement {
    let cells = people.iter().enumerate().map(|(index, person)| {
        let pick = Pick::person(person);
        person_cell(index, person, highlighted == Some(index), directory).on_click(
            cx.listener(move |switcher, _, window, cx| switcher.pick(pick.clone(), window, cx)),
        )
    });
    h_flex()
        .flex_none()
        .mx(px(6.))
        .items_start()
        .children(cells)
        .into_any_element()
}

fn person_cell(
    index: usize,
    person: &TopPerson,
    highlighted: bool,
    directory: &Directory,
) -> Stateful<Div> {
    let (first_name, last_name) = person.name_lines();
    let full_name = SharedString::from(person.name.clone());
    v_flex()
        .id(("switch-top-person", index))
        .debug_selector(move || format!("switcher/people/{index}"))
        .flex_none()
        .w(relative(1. / MAX_TOP_PEOPLE as f32))
        .px(px(2.))
        .py(px(6.))
        .gap(px(4.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(highlighted, |cell| cell.bg(theme::popup_hover()))
        .hover(|cell| cell.bg(theme::popup_hover()))
        .tooltip(move |window, cx| Tooltip::new(full_name.clone()).build(window, cx))
        .child(person_avatar(
            directory,
            Some(&person.user_id),
            &person.name,
            PERSON_AVATAR,
        ))
        .child(
            v_flex()
                .w_full()
                .child(name_line(first_name, theme::text()))
                .child(name_line(last_name, theme::text_muted())),
        )
}

fn name_line(name: &str, color: Hsla) -> Div {
    div()
        .w_full()
        .truncate()
        .text_center()
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(color)
        .child(name.to_owned())
}
